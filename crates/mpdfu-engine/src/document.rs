//! [`Document`]: an opened PDF held in memory.
//!
//! Opening delegates parsing and standard security-handler decryption to
//! the `lopdf` crate (MIT) and maps every failure onto the runtime error
//! taxonomy of `mpdfu-runtime` — password failures become the password
//! category (exit code 4), malformed input becomes the unsupported-input
//! category (exit 5), and missing files become input-unavailable
//! (exit 3). Neither the password nor any derived key material is ever
//! stored in this type's fields we expose, logged, or included in error
//! text: `Document`'s `Debug` output is deliberately limited to the page
//! count, version, and source path.
//!
//! Page operations work on a flattened page tree: inheritable page
//! attributes (resources, boxes, rotation) are materialised onto each
//! retained page first, then the root `/Pages` node is rewritten. That
//! makes remove/reorder/extract/import behave the same regardless of how
//! deeply the source nested its page tree, and keeps outline and form
//! references (which point at page objects) valid across the rewrite.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use lopdf::{Dictionary, Object, ObjectId};
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::error::PasswordReason;
use mpdfu_runtime::{MpdfuError, Result};

use crate::model::{
    AnnotationInfo, DocumentInfo, DocumentMetadata, EmbeddedFileInfo, EncryptionInfo,
    FormFieldInfo, PageBox, PageInfo, RenderedPage,
};

type Ldoc = lopdf::Document;

/// Largest input file the engine will read into memory (512 MiB).
///
/// PDFs larger than this are rejected with an unsupported-input error
/// instead of risking unbounded memory use on a single hostile file.
pub const MAX_INPUT_BYTES: u64 = 512 * 1024 * 1024;

/// Depth bound for object-graph walks on untrusted input.
const MAX_WALK_DEPTH: usize = 100;

/// PDF header versions the engine accepts (PDF 1.0 through 2.0).
const SUPPORTED_VERSIONS: [&str; 9] = [
    "1.0", "1.1", "1.2", "1.3", "1.4", "1.5", "1.6", "1.7", "2.0",
];

/// Lock a mutex, recovering the inner value if a previous holder panicked.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Map a parser error onto the runtime taxonomy.
///
/// The password itself is never included: only whether one was supplied
/// (to distinguish "required" from "incorrect") influences the result.
pub(crate) fn map_lopdf_error(
    err: lopdf::Error,
    path: Option<PathBuf>,
    password_supplied: bool,
) -> MpdfuError {
    match err {
        lopdf::Error::InvalidPassword
        | lopdf::Error::Decryption(lopdf::encryption::DecryptionError::IncorrectPassword) => {
            if password_supplied {
                MpdfuError::password_incorrect(path)
            } else {
                MpdfuError::password_required(path)
            }
        }
        lopdf::Error::Unimplemented(message) if message.contains("password") => {
            MpdfuError::password_required(path)
        }
        lopdf::Error::UnsupportedSecurityHandler(_) => {
            MpdfuError::unsupported("the document uses a security handler that is not supported")
        }
        lopdf::Error::IO(io_err) => MpdfuError::Io(io_err),
        other => MpdfuError::unsupported(format!("could not parse the PDF document: {other}")),
    }
}

/// Standard password padding string from the PDF specification
/// (Algorithm 2 padding), used to pad/truncate legacy passwords.
const PASSWORD_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Pad or truncate a legacy password to 32 bytes (spec Algorithm 2).
fn pad_password(password: &[u8]) -> Vec<u8> {
    let mut padded = Vec::with_capacity(32);
    let take = password.len().min(32);
    padded.extend_from_slice(&password[..take]);
    padded.extend_from_slice(&PASSWORD_PADDING[..32 - take]);
    padded
}

/// RC4 through the parser library's crypt filter.
fn rc4(key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    use lopdf::encryption::crypt_filters::{CryptFilter, Rc4CryptFilter};
    Rc4CryptFilter.encrypt(key, data).ok()
}

/// Recover the user password from an owner password for the legacy
/// MD5-based revisions (R2-R4) using spec Algorithm 7.
///
/// The pinned parser authenticates owner passwords correctly for these
/// revisions but then derives the file key from the owner password
/// itself, which garbles string decryption; AES-256 revisions (R5/R6)
/// do not have the problem and are left untouched. Recovery returns
/// `None` for modern revisions or anything unexpected, in which case
/// the supplied password is used unchanged.
fn recover_user_password(doc: &Ldoc, owner_password: &str) -> Option<String> {
    use md5::{Digest, Md5};

    let encrypt_dict = doc.get_encrypted().ok()?;
    let revision = encrypt_dict
        .get(b"R")
        .ok()
        .and_then(|o| int_value(doc, o))
        .unwrap_or(2);
    if revision >= 5 {
        return None;
    }
    let owner_value = encrypt_dict.get(b"O").ok()?.as_str().ok()?;
    if owner_value.len() != 32 {
        return None;
    }
    let key_len = if revision <= 2 {
        5_usize
    } else {
        let bits = encrypt_dict
            .get(b"Length")
            .ok()
            .and_then(|o| int_value(doc, o))
            .unwrap_or(128);
        usize::try_from(bits).ok()?.div_ceil(8).clamp(5, 16)
    };
    let padded_owner = pad_password(owner_password.as_bytes());
    let mut digest = Md5::digest(&padded_owner).to_vec();
    if revision >= 3 {
        for _ in 0..50 {
            digest = Md5::digest(&digest[..key_len]).to_vec();
        }
    }
    let owner_key = &digest[..key_len];
    let recovered = if revision <= 2 {
        rc4(owner_key, owner_value)?
    } else {
        let mut data = owner_value.to_vec();
        for mask in (0_u8..=19).rev() {
            let key: Vec<u8> = owner_key.iter().map(|b| b ^ mask).collect();
            data = rc4(&key, &data)?;
        }
        data
    };
    if recovered.len() != 32 {
        return None;
    }
    // Strip the longest suffix that is a prefix of the padding string.
    let mut suffix = 0_usize;
    for candidate in (0..=32_usize).rev() {
        if recovered[32 - candidate..] == PASSWORD_PADDING[..candidate] {
            suffix = candidate;
            break;
        }
    }
    Some(String::from_utf8_lossy(&recovered[..32 - suffix]).into_owned())
}

/// Whether the tail of the file mentions `/Encrypt` (cheap gate for
/// the owner-password pre-check; false positives only cost a parse).
fn looks_encrypted(bytes: &[u8]) -> bool {
    let tail = if bytes.len() > 1_048_576 {
        &bytes[bytes.len() - 1_048_576..]
    } else {
        bytes
    };
    tail.windows(8).any(|window| window == b"/Encrypt")
}

/// Resolve the effective password to pass to the parser: unchanged for
/// user passwords, recovered user password for legacy owner passwords.
fn effective_password(bytes: &[u8], password: &str) -> String {
    if password.is_empty() || !looks_encrypted(bytes) {
        return password.to_owned();
    }
    let placeholder = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lopdf::Document::load_mem(bytes)
    }));
    let Ok(Ok(doc)) = placeholder else {
        return password.to_owned();
    };
    if !doc.is_encrypted() {
        return password.to_owned();
    }
    if doc.authenticate_user_password(password).is_ok() {
        return password.to_owned();
    }
    if doc.authenticate_owner_password(password).is_ok() {
        if let Some(recovered) = recover_user_password(&doc, password) {
            return recovered;
        }
    }
    password.to_owned()
}

fn usage(message: String) -> MpdfuError {
    MpdfuError::usage(message)
}

fn unsupported(message: String) -> MpdfuError {
    MpdfuError::unsupported(message)
}

/// Cached serialised form of a document, keyed by mutation generation.
pub(crate) struct CachedBytes {
    /// Generation the bytes belong to.
    pub generation: u64,
    /// Serialised PDF bytes.
    pub bytes: Arc<Vec<u8>>,
}

/// Cached rendered page, keyed by mutation generation and request.
pub(crate) struct CachedRender {
    /// Generation the render belongs to.
    pub generation: u64,
    /// 1-based page number.
    pub page_number: u32,
    /// `f64::to_bits` of the render scale.
    pub scale_bits: u64,
    /// The rendered page (cloned out of the cache on a hit).
    pub image: RenderedPage,
}

/// An opened PDF document.
///
/// Obtain one with [`crate::PdfEngine::open`] or [`Document::open`].
/// Mutating methods ([`Document::remove_pages`], [`Document::import_pages`],
/// and so on) change only the in-memory document; nothing reaches disk
/// until [`Document::save_as`] writes through the runtime atomic-write
/// API. That API refuses to replace an existing file unless the caller
/// passes overwrite options, so the input file can never be clobbered by
/// accident.
pub struct Document {
    /// Parsed (and, when a password was given, decrypted) document.
    pub(crate) inner: Ldoc,
    /// Path the document was opened from, when it came from a file.
    pub(crate) source_path: Option<PathBuf>,
    /// Exact bytes the document was parsed from. Signature verification
    /// and incremental updates need the original image, not a re-parse.
    pub(crate) source_bytes: Option<Arc<Vec<u8>>>,
    /// Bumped by every mutation so caches can tell stale entries apart.
    pub(crate) generation: u64,
    /// Lazily serialised bytes for rendering, rebuilt per generation.
    pub(crate) serialized: Mutex<Option<CachedBytes>>,
    /// Most recent rendered page (single-entry cache).
    pub(crate) render_cache: Mutex<Option<CachedRender>>,
    /// Whether the source file carried a linearization dictionary.
    pub(crate) linearized_hint: bool,
}

#[allow(
    clippy::missing_fields_in_debug,
    reason = "the inner document can hold derived key material and must never be printed"
)]
impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Deliberately narrow: the inner parser document can hold derived
        // key material, which must never reach log output.
        f.debug_struct("Document")
            .field("page_count", &self.page_count())
            .field("pdf_version", &self.inner.version)
            .field("source_path", &self.source_path)
            .finish()
    }
}

impl Document {
    /// Open the document at `path`, decrypting with `password` when the
    /// file is protected (`None` also works for files whose user password
    /// is empty).
    ///
    /// # Errors
    ///
    /// - [`MpdfuError::InputUnavailable`] when the file cannot be read.
    /// - Password category (exit 4) when a password is required but
    ///   missing, or when the supplied password is wrong.
    /// - [`MpdfuError::Unsupported`] when the file is malformed, exceeds
    ///   the size bound, or uses an unsupported security handler.
    pub fn open(path: &Path, password: Option<&str>) -> Result<Self> {
        let metadata = std::fs::metadata(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        if !metadata.is_file() {
            return Err(MpdfuError::input_unavailable(
                path,
                "the path is not a regular file",
            ));
        }
        if metadata.len() > MAX_INPUT_BYTES {
            return Err(unsupported(format!(
                "the file is larger than the {} MiB input limit",
                MAX_INPUT_BYTES / (1024 * 1024)
            )));
        }
        let bytes = std::fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        Self::open_from_bytes_inner(&bytes, password, Some(path.to_path_buf()))
    }

    /// Open a document already held in memory (for example bytes produced
    /// by a fixture generator, a download-free test, or another tool).
    ///
    /// # Errors
    ///
    /// Same categories as [`Document::open`], except that a missing file
    /// cannot occur.
    pub fn open_from_bytes(bytes: &[u8], password: Option<&str>) -> Result<Self> {
        Self::open_from_bytes_inner(bytes, password, None)
    }

    fn open_from_bytes_inner(
        bytes: &[u8],
        password: Option<&str>,
        source_path: Option<PathBuf>,
    ) -> Result<Self> {
        if bytes.len() as u64 > MAX_INPUT_BYTES {
            return Err(unsupported(format!(
                "the input is larger than the {} MiB limit",
                MAX_INPUT_BYTES / (1024 * 1024)
            )));
        }
        let password_supplied = password.is_some();
        let owned_password = password.map(|pw| effective_password(bytes, pw));
        // Contain any parser panic on hostile input as a typed error.
        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let options = lopdf::LoadOptions {
                password: owned_password,
                ..lopdf::LoadOptions::default()
            };
            lopdf::Document::load_mem_with_options(bytes, options)
        }));
        let inner = match loaded {
            Ok(Ok(doc)) => doc,
            Ok(Err(err)) => return Err(map_lopdf_error(err, source_path, password_supplied)),
            Err(_) => {
                return Err(unsupported(
                    "the parser failed on this input; the failure was contained".to_owned(),
                ));
            }
        };
        if inner.is_encrypted() {
            // The parser returns a still-encrypted placeholder when no
            // usable password was given; report that uniformly.
            return Err(MpdfuError::Password {
                reason: PasswordReason::Required,
                path: source_path,
            });
        }
        if !SUPPORTED_VERSIONS.contains(&inner.version.as_str()) {
            let shown: String = inner.version.chars().take(32).collect();
            return Err(unsupported(format!(
                "unsupported PDF version '{shown}'; expected a version from 1.0 to 2.0"
            )));
        }
        if !has_readable_page_tree(&inner) {
            // Lenient parsing can "succeed" on a truncated file while
            // leaving no usable catalog/page tree. Such input is
            // reported as unsupported instead of opening as an empty
            // document. (A genuinely empty, well-formed page tree with
            // a readable `/Kids` array still opens.)
            return Err(unsupported(
                "the document has no readable catalog or page tree".to_owned(),
            ));
        }
        let linearized_hint = detect_linearized(&inner);
        Ok(Self {
            inner,
            source_path,
            source_bytes: Some(Arc::new(bytes.to_vec())),
            generation: 0,
            serialized: Mutex::new(None),
            render_cache: Mutex::new(None),
            linearized_hint,
        })
    }

    /// Number of pages in the document.
    #[must_use]
    pub fn page_count(&self) -> u32 {
        u32::try_from(self.inner.get_pages().len()).unwrap_or(u32::MAX)
    }

    /// PDF version string from the file header (for example `1.7`).
    #[must_use]
    pub fn pdf_version(&self) -> &str {
        &self.inner.version
    }

    /// Path this document was opened from, if any.
    #[must_use]
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// Whether the file this document came from was encrypted.
    #[must_use]
    pub fn was_encrypted(&self) -> bool {
        self.inner.was_encrypted()
    }

    /// Inspect the whole document as plain serialisable data.
    ///
    /// This never fails: unreadable sub-structures (for example a broken
    /// outline) degrade to empty lists rather than errors, which keeps
    /// inspection usable on damaged files that could still be opened.
    #[must_use]
    pub fn inspect(&self) -> DocumentInfo {
        let doc = &self.inner;
        let pages_map = doc.get_pages();
        let mut pages = Vec::with_capacity(pages_map.len());
        for (page_number, page_id) in &pages_map {
            pages.push(page_info_for(doc, *page_number, *page_id));
        }
        let annotations = collect_annotations(doc, &pages_map);
        let form_fields = collect_form_fields(doc, &pages_map);
        let outlines = capture_outlines_by_id(doc)
            .into_iter()
            .map(|(title, level, page_id)| OutlineEntryOut {
                title,
                level,
                page_id,
            })
            .map(|entry| crate::model::OutlineEntry {
                page_number: pages_map
                    .iter()
                    .find(|(_, id)| **id == entry.page_id)
                    .map(|(number, _)| *number),
                title: entry.title,
                level: entry.level,
            })
            .collect();
        DocumentInfo {
            page_count: self.page_count(),
            pages,
            pdf_version: doc.version.clone(),
            linearized: self.linearized_hint || detect_linearized(doc),
            tagged: is_tagged(doc),
            encryption: encryption_info(doc),
            outlines,
            annotations: annotations.clone(),
            form_fields: form_fields.clone(),
            has_form: has_acroform(doc) || !form_fields.is_empty() || has_widget(&annotations),
            has_signatures: has_signatures(doc),
            embedded_files: collect_embedded_files(doc, &pages_map),
            metadata: metadata_of(doc),
        }
    }

    /// Inspection facts for one page (1-based).
    ///
    /// # Errors
    /// Usage error when `page_number` is out of range.
    pub fn page_info(&self, page_number: u32) -> Result<PageInfo> {
        let pages = self.inner.get_pages();
        match pages.get(&page_number) {
            Some(page_id) => Ok(page_info_for(&self.inner, page_number, *page_id)),
            None => Err(usage(format!(
                "page {page_number} is out of range; the document has {} page(s)",
                self.page_count()
            ))),
        }
    }

    /// Estimated standalone byte weight of one page (1-based), used for
    /// size-based splitting.
    ///
    /// The estimate is the page's own content-stream bytes plus a small fixed
    /// per-page object/xref allowance and a nominal allowance for annotations.
    /// It deliberately excludes large shared objects (for example an embedded
    /// file stream): cloning and serialising the whole document once per page
    /// made a 500 MB split quadratic in file size. This estimate is linear in
    /// page count and keeps the documented "size mode is approximate" contract.
    ///
    /// # Errors
    /// Usage error when `page_number` is out of range or the page dictionary
    /// cannot be resolved.
    pub fn page_weight_bytes(&self, page_number: u32) -> Result<u64> {
        let pages = self.inner.get_pages();
        let page_id = pages.get(&page_number).ok_or_else(|| {
            usage(format!(
                "page {page_number} is out of range; the document has {} page(s)",
                self.page_count()
            ))
        })?;
        let dict = self
            .inner
            .get_dictionary(*page_id)
            .map_err(|err| usage(format!("cannot resolve page {page_number}: {err}")))?;
        // Conservative per-page allowance: page dictionary, inherited
        // resources, shared font/resource references and xref entry. Measured
        // against the small-document size-split contract.
        let mut bytes = 1024_u64;
        if let Ok(contents) = dict.get(b"Contents") {
            match contents {
                Object::Array(items) => {
                    for item in items {
                        bytes = bytes.saturating_add(stream_weight(&self.inner, item));
                    }
                }
                other => bytes = bytes.saturating_add(stream_weight(&self.inner, other)),
            }
        }
        if let Ok(annots) = dict.get(b"Annots") {
            let count = match annots {
                Object::Array(items) => items.len(),
                _ => 1,
            };
            bytes = bytes
                .saturating_add(128_u64.saturating_mul(u64::try_from(count).unwrap_or(u64::MAX)));
        }
        Ok(bytes)
    }

    /// Serialise the document to PDF bytes in memory.
    ///
    /// The output is a freshly written file image: page order, outlines,
    /// annotations, forms, metadata, and attachments reflect the current
    /// in-memory state. If the document was opened from an encrypted
    /// file, the serialised copy is not encrypted (see the save warnings
    /// produced by [`Document::save_as`]).
    ///
    /// # Errors
    /// Unsupported-input category wrapping the serialisation failure.
    pub fn to_bytes(&mut self) -> Result<Vec<u8>> {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut bytes = Vec::new();
            let result = self.inner.save_to(&mut bytes);
            (result, bytes)
        }));
        match outcome {
            Ok((Ok(()), bytes)) => Ok(bytes),
            Ok((Err(err), _)) => Err(MpdfuError::Io(err)),
            Err(_) => Err(unsupported(
                "serialising the document failed; the failure was contained".to_owned(),
            )),
        }
    }

    /// A detached clone of this document for non-mutating previews.
    ///
    /// The clone shares no mutation state with the source: caches start
    /// empty and its generation restarts at zero. Preview operations can
    /// therefore rewrite the clone freely without touching the opened
    /// document.
    #[must_use]
    pub(crate) fn clone_for_preview(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            source_path: self.source_path.clone(),
            source_bytes: self.source_bytes.clone(),
            generation: 0,
            serialized: Mutex::new(None),
            render_cache: Mutex::new(None),
            linearized_hint: self.linearized_hint,
        }
    }

    /// Exact bytes the document would currently serialise to, without
    /// mutating it or the cache held by rendering.
    pub(crate) fn to_bytes_for_inspection(&self) -> Result<Vec<u8>> {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut cloned = self.inner.clone();
            let mut bytes = Vec::new();
            let result = cloned.save_to(&mut bytes);
            (result, bytes)
        }));
        match outcome {
            Ok((Ok(()), bytes)) => Ok(bytes),
            Ok((Err(err), _)) => Err(MpdfuError::Io(err)),
            Err(_) => Err(unsupported(
                "serialising the document for inspection failed; the failure was contained"
                    .to_owned(),
            )),
        }
    }

    /// Serialised bytes for the renderer, cached per generation.
    ///
    /// Works on a clone of the parsed document so rendering never needs
    /// `&mut self`, and never mutates the opened document.
    pub(crate) fn serialized_bytes(&self) -> Result<Arc<Vec<u8>>> {
        {
            let guard = lock(&self.serialized);
            if let Some(cached) = guard.as_ref() {
                if cached.generation == self.generation {
                    return Ok(Arc::clone(&cached.bytes));
                }
            }
        }
        let generation = self.generation;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut cloned = self.inner.clone();
            let mut bytes = Vec::new();
            let result = cloned.save_to(&mut bytes);
            (result, bytes)
        }));
        let bytes = match outcome {
            Ok((Ok(()), bytes)) => Arc::new(bytes),
            Ok((Err(err), _)) => return Err(MpdfuError::Io(err)),
            Err(_) => {
                return Err(unsupported(
                    "serialising the document for rendering failed; the failure was contained"
                        .to_owned(),
                ));
            }
        };
        let mut guard = lock(&self.serialized);
        *guard = Some(CachedBytes {
            generation,
            bytes: Arc::clone(&bytes),
        });
        Ok(bytes)
    }

    /// Save the document to `path` through the runtime atomic-write API.
    ///
    /// The bytes are fully serialised in memory first; the write then
    /// stages to a temporary file and atomically replaces the target, so
    /// a failure leaves any previous target (including the input file)
    /// byte-for-byte intact. An existing target is refused unless
    /// `options` enables overwrite, matching
    /// [`WriteOptions`] collision semantics (exit code 6).
    ///
    /// # Errors
    ///
    /// - Output-collision category when the target exists and overwrite
    ///   was not requested.
    /// - I/O category when the staged write fails.
    pub fn save_as(
        &mut self,
        path: &Path,
        options: &WriteOptions,
    ) -> Result<crate::model::OperationSummary> {
        self.save_as_with_check(path, options, || Ok(()))
    }

    /// Save atomically, invoking `before_commit` after serialization and
    /// immediately before the atomic writer starts committing output.
    ///
    /// A callback error leaves the destination and document unchanged.
    ///
    /// # Errors
    ///
    /// - Any error returned by `before_commit`.
    /// - Output-collision category when the target exists and overwrite
    ///   was not requested.
    /// - I/O category when the staged write fails.
    pub fn save_as_with_check<F>(
        &mut self,
        path: &Path,
        options: &WriteOptions,
        before_commit: F,
    ) -> Result<crate::model::OperationSummary>
    where
        F: FnOnce() -> Result<()>,
    {
        let pages_before = self.page_count();
        let bytes = self.to_bytes()?;
        before_commit()?;
        write_atomic_with(path, &bytes, options)?;
        let mut warnings = Vec::new();
        if self.was_encrypted() {
            warnings.push(
                "the source document was encrypted; this saved copy is not encrypted".to_owned(),
            );
        }
        if self.linearized_hint {
            warnings.push(
                "linearization hints from the source file are not preserved in the saved copy"
                    .to_owned(),
            );
        }
        Ok(crate::model::OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings,
        })
    }

    /// Save with default options: refuse to replace an existing target.
    ///
    /// # Errors
    /// See [`Document::save_as`].
    pub fn save(&mut self, path: &Path) -> Result<crate::model::OperationSummary> {
        self.save_as(path, &WriteOptions::new())
    }

    /// Mark the document mutated: bump the generation and clear caches.
    pub(crate) fn touch(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        *lock(&self.serialized) = None;
        *lock(&self.render_cache) = None;
    }

    /// Validate that every number in `numbers` is an existing page.
    pub(crate) fn require_in_range(&self, numbers: &[u32], operation: &str) -> Result<()> {
        let count = self.page_count();
        for number in numbers {
            if *number == 0 || *number > count {
                return Err(usage(format!(
                    "{operation}: page {number} is out of range; the document has {count} page(s)"
                )));
            }
        }
        Ok(())
    }

    /// Rewrite the page tree to keep exactly `retained` pages, in order.
    ///
    /// Shared core of remove/reorder/extract. Outlines and form fields
    /// are rebuilt from the surviving pages afterwards; anything that
    /// pointed only at removed pages is reported in the summary.
    pub(crate) fn retain_pages(
        &mut self,
        retained_ids: &[ObjectId],
    ) -> Result<crate::model::OperationSummary> {
        self.retain_pages_with_check(retained_ids, || Ok(()))
    }

    pub(crate) fn retain_pages_with_check<F>(
        &mut self,
        retained_ids: &[ObjectId],
        mut check: F,
    ) -> Result<crate::model::OperationSummary>
    where
        F: FnMut() -> Result<()>,
    {
        let pages_before = self.page_count();
        let mut warnings = Vec::new();
        let captured_outlines = capture_outlines_by_id(&self.inner);
        let fields_before = collect_form_fields(&self.inner, &self.inner.get_pages()).len();

        for page_id in retained_ids {
            check()?;
            materialize_page(&mut self.inner, *page_id)?;
        }
        check()?;
        let root_id = root_pages_id(&self.inner)?;
        set_root_kids(&mut self.inner, root_id, retained_ids)?;
        for page_id in retained_ids {
            set_page_parent(&mut self.inner, *page_id, root_id)?;
        }

        let retained_set: HashSet<ObjectId> = retained_ids.iter().copied().collect();
        let removed_ids: Vec<ObjectId> = self
            .inner
            .get_pages()
            .values()
            .copied()
            .filter(|id| !retained_set.contains(id))
            .collect();
        clear_acroform_fields(&mut self.inner);
        delete_outlines(&mut self.inner);
        for removed in &removed_ids {
            self.inner.objects.remove(removed);
        }
        self.inner.prune_objects();

        let fields_after = rebuild_acroform_fields(&mut self.inner);
        if fields_before > fields_after {
            warnings.push(format!(
                "{0} form field(s) were attached only to removed pages and are no longer listed in the form dictionary",
                fields_before - fields_after
            ));
        }

        let mut kept_outlines: Vec<(String, u32, ObjectId)> = captured_outlines
            .iter()
            .filter(|(_, _, page_id)| retained_set.contains(page_id))
            .cloned()
            .collect();
        // Present surviving entries in the new page order.
        let retained_positions: HashMap<ObjectId, usize> = retained_ids
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        kept_outlines.sort_by_key(|(_, _, page_id)| {
            retained_positions
                .get(page_id)
                .copied()
                .unwrap_or(usize::MAX)
        });
        let dropped_outlines = captured_outlines.len() - kept_outlines.len();
        if dropped_outlines > 0 {
            warnings.push(format!(
                "{dropped_outlines} outline entry(ies) pointed to removed pages and were dropped"
            ));
        }
        if !kept_outlines.is_empty() {
            rebuild_outlines(&mut self.inner, &kept_outlines)?;
            warnings.push(
                "outline entries were rebuilt; per-entry styling attributes are not preserved"
                    .to_owned(),
            );
        }

        self.touch();
        Ok(crate::model::OperationSummary {
            pages_before,
            pages_after: self.page_count(),
            warnings,
        })
    }
}

/// Temporary carrier used while converting outline captures for display.
struct OutlineEntryOut {
    /// Entry title.
    title: String,
    /// Nesting level.
    level: u32,
    /// Target page object id.
    page_id: ObjectId,
}

// ---------------------------------------------------------------------------
// Small object helpers
// ---------------------------------------------------------------------------

/// Dictionary of an object (stream dictionaries included), if any.
pub(crate) fn dict_of_object(object: &Object) -> Option<&Dictionary> {
    match object {
        Object::Dictionary(dict) => Some(dict),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

/// Resolve references (bounded) to the underlying object.
/// Byte weight of one content-stream object, resolved through indirect refs.
fn stream_weight(doc: &Ldoc, object: &Object) -> u64 {
    match resolve(doc, object) {
        Some(Object::Stream(stream)) => u64::try_from(stream.content.len()).unwrap_or(u64::MAX),
        _ => 0,
    }
}

pub(crate) fn resolve<'a>(doc: &'a Ldoc, object: &'a Object) -> Option<&'a Object> {
    match doc.dereference(object) {
        Ok((_, resolved)) => Some(resolved),
        Err(_) => None,
    }
}

/// Owned clone of the dictionary an object (or reference to one) holds.
pub(crate) fn resolved_dict_owned(doc: &Ldoc, object: &Object) -> Option<Dictionary> {
    let resolved = resolve(doc, object)?;
    dict_of_object(resolved).cloned()
}

/// Owned clone of the array an object (or reference to one) holds.
pub(crate) fn resolved_array_owned(doc: &Ldoc, object: &Object) -> Option<Vec<Object>> {
    let resolved = resolve(doc, object)?;
    match resolved {
        Object::Array(items) => Some(items.clone()),
        _ => None,
    }
}

/// Decode a PDF name, expanding `#XX` hex escapes.
pub(crate) fn decode_pdf_name(bytes: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'#' && index + 2 < bytes.len() {
            let hi = (bytes[index + 1] as char).to_digit(16);
            let lo = (bytes[index + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push(u8::try_from((hi << 4) | lo).unwrap_or(0));
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Name value of a dictionary key, resolved, if present.
pub(crate) fn dict_name(doc: &Ldoc, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let value = dict.get(key).ok()?;
    let resolved = resolve(doc, value)?;
    match resolved {
        Object::Name(bytes) => Some(decode_pdf_name(bytes)),
        _ => None,
    }
}

/// Plain-text rendering of an object value, when it has one.
pub(crate) fn text_value(doc: &Ldoc, object: &Object) -> Option<String> {
    text_value_depth(doc, object, 0)
}

fn text_value_depth(doc: &Ldoc, object: &Object, depth: usize) -> Option<String> {
    if depth > MAX_WALK_DEPTH {
        return None;
    }
    let resolved = resolve(doc, object).unwrap_or(object);
    match resolved {
        Object::String(..) => lopdf::decode_text_string(resolved).ok(),
        Object::Name(bytes) => Some(decode_pdf_name(bytes)),
        Object::Integer(value) => Some(value.to_string()),
        Object::Real(value) => Some(value.to_string()),
        Object::Boolean(value) => Some(value.to_string()),
        Object::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| text_value_depth(doc, item, depth + 1))
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(", "))
            }
        }
        _ => None,
    }
}

/// Short plain-language summary of any object value (for metadata maps).
pub(crate) fn object_summary(doc: &Ldoc, object: &Object) -> String {
    match text_value(doc, object) {
        Some(text) => text.chars().take(200).collect(),
        None => "non-text value".to_owned(),
    }
}

/// Numeric value of an object (integer or real), resolved.
#[allow(
    clippy::cast_precision_loss,
    reason = "page geometry values are small; precision loss is not observable"
)]
pub(crate) fn float_value(doc: &Ldoc, object: &Object) -> Option<f64> {
    let resolved = resolve(doc, object)?;
    match resolved {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(f64::from(*value)),
        _ => None,
    }
}

/// Integer value of an object, resolved (whole reals accepted).
#[allow(
    clippy::cast_possible_truncation,
    reason = "range-checked before the cast"
)]
pub(crate) fn int_value(doc: &Ldoc, object: &Object) -> Option<i64> {
    let resolved = resolve(doc, object)?;
    match resolved {
        Object::Integer(value) => Some(*value),
        Object::Real(value) => {
            let f = f64::from(*value);
            if f.fract() == 0.0 && (-9.0e18..=9.0e18).contains(&f) {
                Some(f as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Normalise a four-number array into a [`PageBox`].
pub(crate) fn box_from_array(doc: &Ldoc, object: &Object) -> Option<PageBox> {
    let items = resolved_array_owned(doc, object)?;
    if items.len() != 4 {
        return None;
    }
    let mut numbers = [0.0_f64; 4];
    for (slot, item) in numbers.iter_mut().zip(items.iter()) {
        *slot = float_value(doc, item)?;
    }
    Some(PageBox {
        x1: numbers[0].min(numbers[2]),
        y1: numbers[1].min(numbers[3]),
        x2: numbers[0].max(numbers[2]),
        y2: numbers[1].max(numbers[3]),
    })
}

/// Normalise a rotation to `0..360`.
pub(crate) fn normalize_degrees(degrees: i64) -> i32 {
    let normalized = degrees.rem_euclid(360);
    i32::try_from(normalized).unwrap_or(0)
}

/// Object id of the trailer `/Root` catalog, if present.
pub(crate) fn catalog_id(doc: &Ldoc) -> Option<ObjectId> {
    doc.trailer
        .get(b"Root")
        .ok()
        .and_then(|o| o.as_reference().ok())
}

/// Object id of the root `/Pages` node.
pub(crate) fn root_pages_id(doc: &Ldoc) -> Result<ObjectId> {
    let catalog = doc
        .catalog()
        .map_err(|_| unsupported("the document catalog cannot be read".to_owned()))?;
    catalog
        .get(b"Pages")
        .ok()
        .and_then(|o| o.as_reference().ok())
        .ok_or_else(|| unsupported("the document has no page tree".to_owned()))
}

/// Page object ids in document order.
pub(crate) fn page_ids(doc: &Ldoc) -> Vec<ObjectId> {
    doc.get_pages().values().copied().collect()
}

/// Clone of an inheritable attribute's raw object (page dict first, then
/// ancestors), preserving references for same-document use.
pub(crate) fn inherited_raw(doc: &Ldoc, page_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut current = page_id;
    for _ in 0..MAX_WALK_DEPTH {
        if !visited.insert(current) {
            return None;
        }
        let dict = doc.get_dictionary(current).ok()?;
        if let Ok(value) = dict.get(key) {
            return Some(value.clone());
        }
        current = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

/// Effective rotation of a page (inheritable), normalised.
pub(crate) fn page_rotation(doc: &Ldoc, page_id: ObjectId) -> i32 {
    match inherited_raw(doc, page_id, b"Rotate") {
        Some(raw) => int_value(doc, &raw).map_or(0, normalize_degrees),
        None => 0,
    }
}

/// Inspection facts for one page.
pub(crate) fn page_info_for(doc: &Ldoc, page_number: u32, page_id: ObjectId) -> PageInfo {
    let media_box =
        inherited_raw(doc, page_id, b"MediaBox").and_then(|raw| box_from_array(doc, &raw));
    let crop_box =
        inherited_raw(doc, page_id, b"CropBox").and_then(|raw| box_from_array(doc, &raw));
    let rotation = page_rotation(doc, page_id);
    let base = crop_box.or(media_box);
    let (width, height) = match base {
        Some(b) if rotation == 90 || rotation == 270 => (b.height(), b.width()),
        Some(b) => (b.width(), b.height()),
        None => (0.0, 0.0),
    };
    PageInfo {
        page_number,
        media_box,
        crop_box,
        rotation_degrees: rotation,
        width_points: width,
        height_points: height,
        annotation_count: annot_dicts(doc, page_id).len(),
    }
}

/// Whether the catalog leads to a readable root page tree with a
/// `/Kids` array (possibly empty).
pub(crate) fn has_readable_page_tree(doc: &Ldoc) -> bool {
    let Ok(root_id) = root_pages_id(doc) else {
        return false;
    };
    let Ok(root) = doc.get_dictionary(root_id) else {
        return false;
    };
    match root.get(b"Kids") {
        Ok(kids_obj) => resolved_array_owned(doc, kids_obj).is_some(),
        Err(_) => false,
    }
}

/// Detect a linearization dictionary among the loaded objects.
pub(crate) fn detect_linearized(doc: &Ldoc) -> bool {
    doc.objects
        .values()
        .any(|object| match dict_of_object(object) {
            Some(dict) => dict.has(b"Linearized"),
            None => false,
        })
}

/// Whether the catalog marks the document as tagged.
pub(crate) fn is_tagged(doc: &Ldoc) -> bool {
    let Some(catalog) = doc.catalog().ok() else {
        return false;
    };
    let Some(mark_info_obj) = catalog.get(b"MarkInfo").ok() else {
        return false;
    };
    match resolved_dict_owned(doc, mark_info_obj) {
        Some(dict) => matches!(dict.get(b"Marked"), Ok(Object::Boolean(true))),
        None => false,
    }
}

/// Encryption facts for the opened document.
pub(crate) fn encryption_info(doc: &Ldoc) -> EncryptionInfo {
    if let Some(state) = doc.encryption_state.as_ref() {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "key lengths fit easily; oversized values become None"
        )]
        let key_length_bits = state
            .key_length()
            .and_then(|length| i64::try_from(length).ok());
        return EncryptionInfo {
            encrypted: true,
            version: Some(state.version()),
            revision: Some(state.revision()),
            key_length_bits,
        };
    }
    if doc.is_encrypted() {
        if let Ok(dict) = doc.get_encrypted() {
            let version = dict.get(b"V").ok().and_then(|o| int_value(doc, o));
            let revision = dict.get(b"R").ok().and_then(|o| int_value(doc, o));
            let key_length_bits = dict.get(b"Length").ok().and_then(|o| int_value(doc, o));
            return EncryptionInfo {
                encrypted: true,
                version,
                revision,
                key_length_bits,
            };
        }
        return EncryptionInfo {
            encrypted: true,
            ..EncryptionInfo::default()
        };
    }
    EncryptionInfo::default()
}

/// Document information dictionary as plain metadata.
pub(crate) fn metadata_of(doc: &Ldoc) -> DocumentMetadata {
    let mut metadata = DocumentMetadata::default();
    let Some(info_obj) = doc.trailer.get(b"Info").ok().cloned() else {
        return metadata;
    };
    let Some(dict) = resolved_dict_owned(doc, &info_obj) else {
        return metadata;
    };
    let standard: [(&[u8], &mut Option<String>); 9] = [
        (b"Title", &mut metadata.title),
        (b"Author", &mut metadata.author),
        (b"Subject", &mut metadata.subject),
        (b"Keywords", &mut metadata.keywords),
        (b"Creator", &mut metadata.creator),
        (b"Producer", &mut metadata.producer),
        (b"CreationDate", &mut metadata.creation_date),
        (b"ModDate", &mut metadata.modification_date),
        (b"Trapped", &mut metadata.trapped),
    ];
    let mut standard_keys: HashSet<Vec<u8>> = HashSet::new();
    for (key, slot) in standard {
        standard_keys.insert(key.to_vec());
        if let Ok(value) = dict.get(key) {
            *slot = text_value(doc, value);
        }
    }
    for (key, value) in &dict {
        if !standard_keys.contains(key) {
            metadata.custom.insert(
                String::from_utf8_lossy(key).into_owned(),
                object_summary(doc, value),
            );
        }
    }
    metadata
}

/// Annotation dictionaries of a page (direct and indirect entries).
pub(crate) fn annot_dicts(doc: &Ldoc, page_id: ObjectId) -> Vec<&Dictionary> {
    let mut out = Vec::new();
    let Ok(page) = doc.get_dictionary(page_id) else {
        return out;
    };
    let Some(annots_obj) = page.get(b"Annots").ok() else {
        return out;
    };
    let Some(resolved) = resolve(doc, annots_obj) else {
        return out;
    };
    let Ok(entries) = resolved.as_array() else {
        return out;
    };
    for entry in entries {
        match entry {
            Object::Reference(id) => {
                if let Ok(dict) = doc.get_dictionary(*id) {
                    out.push(dict);
                }
            }
            Object::Dictionary(dict) => out.push(dict),
            _ => {}
        }
    }
    out
}

/// Object ids referenced from a page's `/Annots` array.
pub(crate) fn annot_ref_ids(doc: &Ldoc, page_id: ObjectId) -> Vec<ObjectId> {
    let Ok(page) = doc.get_dictionary(page_id) else {
        return Vec::new();
    };
    let Some(annots_obj) = page.get(b"Annots").ok() else {
        return Vec::new();
    };
    let Some(items) = resolved_array_owned(doc, annots_obj) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_reference().ok())
        .collect()
}

/// Every annotation in the document, in page order.
pub(crate) fn collect_annotations(
    doc: &Ldoc,
    pages_map: &BTreeMap<u32, ObjectId>,
) -> Vec<AnnotationInfo> {
    let mut out = Vec::new();
    for (page_number, page_id) in pages_map {
        for dict in annot_dicts(doc, *page_id) {
            let subtype = dict_name(doc, dict, b"Subtype").unwrap_or_else(|| "Unknown".to_owned());
            let rect = dict
                .get(b"Rect")
                .ok()
                .and_then(|raw| box_from_array(doc, raw));
            let title = dict.get(b"T").ok().and_then(|o| text_value(doc, o));
            let contents = dict.get(b"Contents").ok().and_then(|o| text_value(doc, o));
            out.push(AnnotationInfo {
                page_number: *page_number,
                subtype,
                rect,
                title,
                contents,
            });
        }
    }
    out
}

fn has_widget(annotations: &[AnnotationInfo]) -> bool {
    annotations.iter().any(|a| a.subtype == "Widget")
}

/// Whether the catalog carries an `/AcroForm` entry.
pub(crate) fn has_acroform(doc: &Ldoc) -> bool {
    match doc.catalog() {
        Ok(catalog) => catalog.has(b"AcroForm"),
        Err(_) => false,
    }
}

/// Whether any signature dictionary or signature field exists.
pub(crate) fn has_signatures(doc: &Ldoc) -> bool {
    doc.objects.values().any(|object| {
        let Some(dict) = dict_of_object(object) else {
            return false;
        };
        dict_name(doc, dict, b"Type").as_deref() == Some("Sig")
            || dict_name(doc, dict, b"FT").as_deref() == Some("Sig")
    })
}

// ---------------------------------------------------------------------------
// Form fields
// ---------------------------------------------------------------------------

fn walk_field(
    doc: &Ldoc,
    entry: &Object,
    prefix: &str,
    inherited_ft: Option<&str>,
    out: &mut Vec<FormFieldInfo>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if let Ok(id) = entry.as_reference() {
        if !visited.insert(id) {
            return;
        }
    }
    let Some(dict) = resolved_dict_owned(doc, entry) else {
        return;
    };
    let own_name = dict.get(b"T").ok().and_then(|o| text_value(doc, o));
    let full_name = match (prefix.is_empty(), own_name) {
        (true, Some(name)) => name,
        (false, Some(name)) => format!("{prefix}.{name}"),
        (false, None) => prefix.to_owned(),
        (true, None) => String::new(),
    };
    let own_ft = dict_name(doc, &dict, b"FT");
    let field_type = own_ft.clone().or_else(|| inherited_ft.map(str::to_owned));
    let subtype = dict_name(doc, &dict, b"Subtype");
    let widget_only = subtype.as_deref() == Some("Widget") && !dict.has(b"T") && !dict.has(b"FT");
    let value = dict.get(b"V").ok().and_then(|o| text_value(doc, o));
    if !widget_only && (!full_name.is_empty() || field_type.is_some() || value.is_some()) {
        out.push(FormFieldInfo {
            name: full_name.clone(),
            field_type: field_type.clone().unwrap_or_default(),
            value: value.clone(),
        });
    }
    let kids = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| resolved_array_owned(doc, o))
        .unwrap_or_default();
    for kid in &kids {
        let Some(kid_dict) = resolved_dict_owned(doc, kid) else {
            continue;
        };
        let kid_widget_only = dict_name(doc, &kid_dict, b"Subtype").as_deref() == Some("Widget")
            && !kid_dict.has(b"T")
            && !kid_dict.has(b"FT");
        if kid_widget_only {
            continue;
        }
        walk_field(
            doc,
            kid,
            &full_name,
            field_type.as_deref(),
            out,
            visited,
            depth + 1,
        );
    }
}

/// Fully qualified name assembled from a widget's `/Parent` field chain.
fn widget_field_name(doc: &Ldoc, widget: &Dictionary) -> (String, Option<String>, Option<String>) {
    let mut parts: Vec<String> = Vec::new();
    let mut field_type: Option<String> = None;
    let mut value: Option<String> = None;
    if let Some(name) = widget.get(b"T").ok().and_then(|o| text_value(doc, o)) {
        parts.push(name);
    }
    if let Some(ft) = dict_name(doc, widget, b"FT") {
        field_type = Some(ft);
    }
    if let Some(v) = widget.get(b"V").ok().and_then(|o| text_value(doc, o)) {
        value = Some(v);
    }
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut current = widget
        .get(b"Parent")
        .ok()
        .and_then(|o| o.as_reference().ok());
    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }
        let Some(parent) = doc.get_dictionary(id).ok().cloned() else {
            break;
        };
        if let Some(name) = parent.get(b"T").ok().and_then(|o| text_value(doc, o)) {
            parts.push(name);
        }
        if field_type.is_none() {
            field_type = dict_name(doc, &parent, b"FT");
        }
        if value.is_none() {
            value = parent.get(b"V").ok().and_then(|o| text_value(doc, o));
        }
        current = parent
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    parts.reverse();
    (parts.join("."), field_type, value)
}

/// Interactive form fields from the `AcroForm` field tree, falling back to
/// widget annotations when no usable field tree exists.
pub(crate) fn collect_form_fields(
    doc: &Ldoc,
    pages_map: &BTreeMap<u32, ObjectId>,
) -> Vec<FormFieldInfo> {
    let mut out: Vec<FormFieldInfo> = Vec::new();
    if let Ok(catalog) = doc.catalog() {
        if let Some(acroform_obj) = catalog.get(b"AcroForm").ok().cloned() {
            if let Some(acroform) = resolved_dict_owned(doc, &acroform_obj) {
                if let Some(fields_obj) = acroform.get(b"Fields").ok().cloned() {
                    if let Some(fields) = resolved_array_owned(doc, &fields_obj) {
                        let mut visited: HashSet<ObjectId> = HashSet::new();
                        for field in &fields {
                            walk_field(doc, field, "", None, &mut out, &mut visited, 0);
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        let mut seen: HashSet<String> = HashSet::new();
        for page_id in pages_map.values() {
            for dict in annot_dicts(doc, *page_id) {
                if dict_name(doc, dict, b"Subtype").as_deref() != Some("Widget") {
                    continue;
                }
                let (name, field_type, value) = widget_field_name(doc, dict);
                if name.is_empty() || !seen.insert(name.clone()) {
                    continue;
                }
                out.push(FormFieldInfo {
                    name,
                    field_type: field_type.unwrap_or_default(),
                    value,
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Embedded files
// ---------------------------------------------------------------------------

fn collect_name_tree(
    doc: &Ldoc,
    node: &Dictionary,
    pairs: &mut Vec<(String, Object)>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if let Some(names_obj) = node.get(b"Names").ok().cloned() {
        if let Some(items) = resolved_array_owned(doc, &names_obj) {
            let mut index = 0;
            while index + 1 < items.len() {
                if let Some(key) = text_value(doc, &items[index]) {
                    pairs.push((key, items[index + 1].clone()));
                }
                index += 2;
            }
        }
    }
    if let Some(kids_obj) = node.get(b"Kids").ok().cloned() {
        if let Some(kids) = resolved_array_owned(doc, &kids_obj) {
            for kid in &kids {
                if let Ok(id) = kid.as_reference() {
                    if !visited.insert(id) {
                        continue;
                    }
                }
                if let Some(child) = resolved_dict_owned(doc, kid) {
                    collect_name_tree(doc, &child, pairs, visited, depth + 1);
                }
            }
        }
    }
}

/// Media type declared by an embedded-file stream's `/Params`, if any.
fn embedded_mime_type(doc: &Ldoc, filespec: &Dictionary, stream_key: &[u8]) -> Option<String> {
    let ef_obj = filespec.get(b"EF").ok()?;
    let ef = resolved_dict_owned(doc, ef_obj)?;
    let stream_obj = ef.get(stream_key).ok()?;
    let stream_dict = resolved_dict_owned(doc, stream_obj)?;
    let params_obj = stream_dict.get(b"Params").ok()?;
    let params = resolved_dict_owned(doc, params_obj)?;
    dict_name(doc, &params, b"Subtype")
}

/// Every embedded file from the `/EmbeddedFiles` name tree, plus
/// file-attachment annotations.
pub(crate) fn collect_embedded_files(
    doc: &Ldoc,
    pages_map: &BTreeMap<u32, ObjectId>,
) -> Vec<EmbeddedFileInfo> {
    let mut out: Vec<EmbeddedFileInfo> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut pairs: Vec<(String, Object)> = Vec::new();
    if let Ok(catalog) = doc.catalog() {
        if let Some(names_obj) = catalog.get(b"Names").ok().cloned() {
            if let Some(names) = resolved_dict_owned(doc, &names_obj) {
                if let Some(ef_obj) = names.get(b"EmbeddedFiles").ok().cloned() {
                    if let Some(ef_tree) = resolved_dict_owned(doc, &ef_obj) {
                        let mut visited: HashSet<ObjectId> = HashSet::new();
                        collect_name_tree(doc, &ef_tree, &mut pairs, &mut visited, 0);
                    }
                }
            }
        }
    }
    for (name, value_obj) in &pairs {
        let Some(filespec) = resolved_dict_owned(doc, value_obj) else {
            continue;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        let description = filespec.get(b"Desc").ok().and_then(|o| text_value(doc, o));
        let mime_type = embedded_mime_type(doc, &filespec, b"F")
            .or_else(|| embedded_mime_type(doc, &filespec, b"UF"));
        out.push(EmbeddedFileInfo {
            name: name.clone(),
            description,
            mime_type,
        });
    }
    for page_id in pages_map.values() {
        for dict in annot_dicts(doc, *page_id) {
            if dict_name(doc, dict, b"Subtype").as_deref() != Some("FileAttachment") {
                continue;
            }
            let Some(fs_obj) = dict.get(b"FS").ok().cloned() else {
                continue;
            };
            let Some(filespec) = resolved_dict_owned(doc, &fs_obj) else {
                continue;
            };
            let name = filespec
                .get(b"UF")
                .ok()
                .and_then(|o| text_value(doc, o))
                .or_else(|| filespec.get(b"F").ok().and_then(|o| text_value(doc, o)))
                .or_else(|| dict.get(b"Contents").ok().and_then(|o| text_value(doc, o)))
                .unwrap_or_else(|| "attachment".to_owned());
            if !seen.insert(name.clone()) {
                continue;
            }
            let description = filespec.get(b"Desc").ok().and_then(|o| text_value(doc, o));
            let mime_type = embedded_mime_type(doc, &filespec, b"F")
                .or_else(|| embedded_mime_type(doc, &filespec, b"UF"));
            out.push(EmbeddedFileInfo {
                name,
                description,
                mime_type,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Page-tree and object helpers for mutation
// ---------------------------------------------------------------------------

/// Allocate a fresh object id, failing cleanly instead of overflowing.
pub(crate) fn allocate_id(doc: &mut Ldoc) -> Result<ObjectId> {
    let next = doc
        .max_id
        .checked_add(1)
        .ok_or_else(|| usage("the document object-id space is exhausted".to_owned()))?;
    doc.max_id = next;
    Ok((next, 0))
}

/// Add an object, returning its id.
pub(crate) fn add_object_checked(doc: &mut Ldoc, object: Object) -> Result<ObjectId> {
    let id = allocate_id(doc)?;
    doc.objects.insert(id, object);
    Ok(id)
}

/// PDF number object for a page-geometry value.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "whole-point geometry is exact; fractions round-trip through f32 like the parser"
)]
pub(crate) fn number_object(value: f64) -> Object {
    if value.fract() == 0.0 && (-9.0e18..=9.0e18).contains(&value) {
        Object::Integer(value as i64)
    } else {
        Object::Real(value as f32)
    }
}

/// Write inheritable attributes a page lacks onto the page itself.
pub(crate) fn materialize_page(doc: &mut Ldoc, page_id: ObjectId) -> Result<()> {
    let mut additions: Vec<(&'static [u8], Object)> = Vec::new();
    for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
        let has_key = doc
            .get_dictionary(page_id)
            .map(|dict| dict.has(key))
            .unwrap_or(false);
        if has_key {
            continue;
        }
        let Some(raw) = inherited_raw(doc, page_id, key) else {
            continue;
        };
        let value = if key == b"Resources" {
            raw
        } else if key == b"Rotate" {
            match int_value(doc, &raw) {
                Some(v) => Object::Integer(v),
                None => continue,
            }
        } else {
            match resolved_array_owned(doc, &raw) {
                Some(items) => Object::Array(items),
                None => continue,
            }
        };
        // Leak-free static keys: the four literals above are 'static.
        let static_key: &'static [u8] = match key {
            b"Resources" => b"Resources",
            b"MediaBox" => b"MediaBox",
            b"CropBox" => b"CropBox",
            _ => b"Rotate",
        };
        additions.push((static_key, value));
    }
    if additions.is_empty() {
        return Ok(());
    }
    let dict = doc
        .get_dictionary_mut(page_id)
        .map_err(|_| unsupported("a page dictionary cannot be updated".to_owned()))?;
    for (key, value) in additions {
        dict.set(key, value);
    }
    Ok(())
}

/// Replace the root page node's kids with `retained`, in order.
pub(crate) fn set_root_kids(
    doc: &mut Ldoc,
    root_id: ObjectId,
    retained: &[ObjectId],
) -> Result<()> {
    let kids: Vec<Object> = retained.iter().map(|id| Object::Reference(*id)).collect();
    let count = i64::try_from(retained.len()).unwrap_or(i64::MAX);
    let dict = doc
        .get_dictionary_mut(root_id)
        .map_err(|_| unsupported("the page tree root cannot be updated".to_owned()))?;
    dict.set(b"Kids", Object::Array(kids));
    dict.set(b"Count", Object::Integer(count));
    Ok(())
}

/// Point a page's `/Parent` at the root page node.
pub(crate) fn set_page_parent(doc: &mut Ldoc, page_id: ObjectId, root_id: ObjectId) -> Result<()> {
    let dict = doc
        .get_dictionary_mut(page_id)
        .map_err(|_| unsupported("a page dictionary cannot be updated".to_owned()))?;
    dict.set(b"Parent", Object::Reference(root_id));
    Ok(())
}

/// Append page ids to the root page node's kids and fix `/Count`.
pub(crate) fn append_to_root(
    doc: &mut Ldoc,
    root_id: ObjectId,
    new_ids: &[ObjectId],
) -> Result<()> {
    // Phase 1 (immutable): current kids length and entry kind.
    enum KidsKind {
        Reference(ObjectId),
        Direct,
        Missing,
    }
    let (kids_len, kind) = {
        let root = doc
            .get_dictionary(root_id)
            .map_err(|_| unsupported("the page tree root cannot be read".to_owned()))?;
        match root.get(b"Kids") {
            Ok(Object::Reference(id)) => {
                let len = resolved_array_owned(doc, &Object::Reference(*id))
                    .map_or(0, |items| items.len());
                (len, KidsKind::Reference(*id))
            }
            Ok(_) => {
                let len = root
                    .get(b"Kids")
                    .ok()
                    .and_then(|o| resolved_array_owned(doc, o))
                    .map_or(0, |items| items.len());
                (len, KidsKind::Direct)
            }
            Err(_) => (0, KidsKind::Missing),
        }
    };
    let additions: Vec<Object> = new_ids.iter().map(|id| Object::Reference(*id)).collect();
    match kind {
        KidsKind::Reference(array_id) => {
            let object = doc.get_object_mut(array_id).map_err(|_| {
                unsupported("the page tree kids array cannot be updated".to_owned())
            })?;
            let array = object
                .as_array_mut()
                .map_err(|_| unsupported("the page tree kids entry is not an array".to_owned()))?;
            array.extend(additions);
        }
        KidsKind::Direct => {
            let root = doc
                .get_dictionary_mut(root_id)
                .map_err(|_| unsupported("the page tree root cannot be updated".to_owned()))?;
            let kids_obj = root
                .get_mut(b"Kids")
                .map_err(|_| unsupported("the page tree kids entry is missing".to_owned()))?;
            let array = kids_obj
                .as_array_mut()
                .map_err(|_| unsupported("the page tree kids entry is not an array".to_owned()))?;
            array.extend(additions);
        }
        KidsKind::Missing => {
            let root = doc
                .get_dictionary_mut(root_id)
                .map_err(|_| unsupported("the page tree root cannot be updated".to_owned()))?;
            root.set(b"Kids", Object::Array(additions));
        }
    }
    let new_count = i64::try_from(kids_len + new_ids.len()).unwrap_or(i64::MAX);
    let root = doc
        .get_dictionary_mut(root_id)
        .map_err(|_| unsupported("the page tree root cannot be updated".to_owned()))?;
    root.set(b"Count", Object::Integer(new_count));
    Ok(())
}

// ---------------------------------------------------------------------------
// Outlines: capture, delete, rebuild
// ---------------------------------------------------------------------------

/// Outline entries as `(title, level, target page object id)`.
pub(crate) fn capture_outlines_by_id(doc: &Ldoc) -> Vec<(String, u32, ObjectId)> {
    let Ok(toc) = doc.get_toc() else {
        return Vec::new();
    };
    let pages = doc.get_pages();
    let mut out = Vec::new();
    for entry in &toc.toc {
        let Ok(page_number) = u32::try_from(entry.page) else {
            continue;
        };
        let Some(page_id) = pages.get(&page_number).copied() else {
            continue;
        };
        let level = u32::try_from(entry.level).unwrap_or(1).max(1);
        out.push((entry.title.clone(), level, page_id));
    }
    out
}

/// Remove every outline object and the catalog `/Outlines` entry.
pub(crate) fn delete_outlines(doc: &mut Ldoc) {
    let Some(outlines_id) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"Outlines").ok())
        .and_then(|o| o.as_reference().ok())
    else {
        return;
    };
    let first = doc
        .get_dictionary(outlines_id)
        .ok()
        .and_then(|d| d.get(b"First").ok())
        .and_then(|o| o.as_reference().ok());
    let mut collected: Vec<ObjectId> = Vec::new();
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<ObjectId> = first.into_iter().collect();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        collected.push(id);
        if let Ok(dict) = doc.get_dictionary(id) {
            if let Ok(next) = dict.get(b"Next").and_then(lopdf::Object::as_reference) {
                stack.push(next);
            }
            if let Ok(child) = dict.get(b"First").and_then(lopdf::Object::as_reference) {
                stack.push(child);
            }
        }
    }
    if let Some(catalog_id) = catalog_id(doc) {
        if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
            catalog.remove(b"Outlines");
        }
    }
    for id in collected {
        doc.objects.remove(&id);
    }
    doc.objects.remove(&outlines_id);
}

/// One node of the outline forest being rebuilt.
struct OutlineNode {
    /// Entry title.
    title: String,
    /// Target page id.
    page_id: ObjectId,
    /// Child entries.
    children: Vec<OutlineNode>,
}

fn parse_outline_level(
    entries: &[(String, u32, ObjectId)],
    index: &mut usize,
    level: u32,
) -> Vec<OutlineNode> {
    let mut nodes = Vec::new();
    while *index < entries.len() && entries[*index].1 >= level {
        if entries[*index].1 > level {
            break;
        }
        let (title, _, page_id) = &entries[*index];
        *index += 1;
        let children = parse_outline_level(entries, index, level + 1);
        nodes.push(OutlineNode {
            title: title.clone(),
            page_id: *page_id,
            children,
        });
    }
    nodes
}

fn build_outline_level(
    doc: &mut Ldoc,
    nodes: &[OutlineNode],
    parent_id: ObjectId,
) -> Result<(Option<ObjectId>, Option<ObjectId>, usize)> {
    if nodes.is_empty() {
        return Ok((None, None, 0));
    }
    let mut sibling_ids: Vec<ObjectId> = Vec::with_capacity(nodes.len());
    for _ in nodes {
        let id = allocate_id(doc)?;
        doc.objects.insert(id, Object::Null);
        sibling_ids.push(id);
    }
    let mut total = 0usize;
    for (position, node) in nodes.iter().enumerate() {
        let own_id = sibling_ids[position];
        let (first, last, descendants) = build_outline_level(doc, &node.children, own_id)?;
        total += 1 + descendants;
        let mut dict = Dictionary::new();
        dict.set(b"Title", lopdf::text_string(&node.title));
        dict.set(b"Parent", Object::Reference(parent_id));
        dict.set(
            b"Dest",
            Object::Array(vec![
                Object::Reference(node.page_id),
                Object::Name(b"Fit".to_vec()),
            ]),
        );
        dict.set(
            b"Count",
            Object::Integer(i64::try_from(descendants).unwrap_or(i64::MAX)),
        );
        if let (Some(first_id), Some(last_id)) = (first, last) {
            dict.set(b"First", Object::Reference(first_id));
            dict.set(b"Last", Object::Reference(last_id));
        }
        if position > 0 {
            dict.set(b"Prev", Object::Reference(sibling_ids[position - 1]));
        }
        if position + 1 < sibling_ids.len() {
            dict.set(b"Next", Object::Reference(sibling_ids[position + 1]));
        }
        doc.objects.insert(own_id, Object::Dictionary(dict));
    }
    Ok((
        sibling_ids.first().copied(),
        sibling_ids.last().copied(),
        total,
    ))
}

/// Rebuild the outline tree from flattened entries.
pub(crate) fn rebuild_outlines(doc: &mut Ldoc, entries: &[(String, u32, ObjectId)]) -> Result<()> {
    delete_outlines(doc);
    if entries.is_empty() {
        return Ok(());
    }
    // Normalise levels: first entry level 1, never jump more than one
    // level deeper than the previous entry.
    let mut normalized: Vec<(String, u32, ObjectId)> = Vec::with_capacity(entries.len());
    let mut previous_level: u32 = 0;
    for (title, level, page_id) in entries {
        let level = (*level).clamp(1, previous_level + 1);
        previous_level = level;
        normalized.push((title.clone(), level, *page_id));
    }
    let catalog_id = catalog_id(doc)
        .ok_or_else(|| unsupported("the document catalog cannot be read".to_owned()))?;
    let outlines_id = allocate_id(doc)?;
    doc.objects.insert(outlines_id, Object::Null);
    {
        let catalog = doc
            .get_dictionary_mut(catalog_id)
            .map_err(|_| unsupported("the document catalog cannot be updated".to_owned()))?;
        catalog.set(b"Outlines", Object::Reference(outlines_id));
    }
    let mut index = 0usize;
    let forest = parse_outline_level(&normalized, &mut index, 1);
    let (first, last, total) = build_outline_level(doc, &forest, outlines_id)?;
    let mut root = Dictionary::new();
    root.set(b"Type", Object::Name(b"Outlines".to_vec()));
    root.set(
        b"Count",
        Object::Integer(i64::try_from(total).unwrap_or(i64::MAX)),
    );
    if let (Some(first_id), Some(last_id)) = (first, last) {
        root.set(b"First", Object::Reference(first_id));
        root.set(b"Last", Object::Reference(last_id));
    }
    doc.objects.insert(outlines_id, Object::Dictionary(root));
    Ok(())
}

// ---------------------------------------------------------------------------
// AcroForm field-list rebuild
// ---------------------------------------------------------------------------

/// Clear the `AcroForm` `/Fields` array in place (no-op without a form).
pub(crate) fn clear_acroform_fields(doc: &mut Ldoc) {
    set_acroform_fields(doc, &[], false);
}

/// Set the `AcroForm` `/Fields` array to `top_fields`.
fn set_acroform_fields(doc: &mut Ldoc, top_fields: &[ObjectId], create: bool) {
    enum Kind {
        Missing,
        Direct,
        Reference(ObjectId),
    }
    let Some(catalog_id) = catalog_id(doc) else {
        return;
    };
    let kind = match doc.get_dictionary(catalog_id) {
        Ok(catalog) => match catalog.get(b"AcroForm") {
            Ok(Object::Reference(id)) => Kind::Reference(*id),
            Ok(Object::Dictionary(_)) => Kind::Direct,
            Ok(_) | Err(_) => Kind::Missing,
        },
        Err(_) => return,
    };
    let fields: Vec<Object> = top_fields.iter().map(|id| Object::Reference(*id)).collect();
    match kind {
        Kind::Reference(acroform_id) => {
            if let Ok(dict) = doc.get_dictionary_mut(acroform_id) {
                dict.set(b"Fields", Object::Array(fields));
            }
        }
        Kind::Direct => {
            if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
                if let Ok(entry) = catalog.get_mut(b"AcroForm") {
                    if let Ok(dict) = entry.as_dict_mut() {
                        dict.set(b"Fields", Object::Array(fields));
                    }
                }
            }
        }
        Kind::Missing => {
            if !create || top_fields.is_empty() {
                return;
            }
            let Ok(new_id) = allocate_id(doc) else {
                return;
            };
            let mut dict = Dictionary::new();
            dict.set(b"Fields", Object::Array(fields));
            doc.objects.insert(new_id, Object::Dictionary(dict));
            if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
                catalog.set(b"AcroForm", Object::Reference(new_id));
            }
        }
    }
}

/// Topmost field object id for a widget annotation, if it has one.
fn top_field_for_widget(doc: &Ldoc, widget_id: ObjectId, widget: &Dictionary) -> Option<ObjectId> {
    if widget.has(b"FT") {
        return Some(widget_id);
    }
    let mut current = widget.get(b"Parent").ok()?.as_reference().ok()?;
    let mut visited: HashSet<ObjectId> = HashSet::new();
    loop {
        if !visited.insert(current) {
            return None;
        }
        let dict = doc.get_dictionary(current).ok()?;
        let type_name = dict_name(doc, dict, b"Type");
        if matches!(
            type_name.as_deref(),
            Some("Pages" | "Catalog" | "StructTreeRoot")
        ) {
            return None;
        }
        if !(dict.has(b"T") || dict.has(b"FT") || dict.has(b"Kids")) {
            return None;
        }
        match dict.get(b"Parent").and_then(lopdf::Object::as_reference) {
            Ok(parent) => {
                let parent_dict = doc.get_dictionary(parent).ok()?;
                if parent_dict.has(b"T") || parent_dict.has(b"FT") || parent_dict.has(b"Kids") {
                    current = parent;
                } else {
                    return Some(current);
                }
            }
            Err(_) => return Some(current),
        }
    }
}

/// Top-level field ids for every widget annotation attached to a page.
pub(crate) fn collect_widget_top_fields(doc: &Ldoc) -> Vec<ObjectId> {
    let mut annot_ids: HashSet<ObjectId> = HashSet::new();
    for page_id in page_ids(doc) {
        annot_ids.extend(annot_ref_ids(doc, page_id));
    }
    let object_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    let mut tops: Vec<ObjectId> = Vec::new();
    let mut seen: HashSet<ObjectId> = HashSet::new();
    for widget_id in object_ids {
        if !annot_ids.contains(&widget_id) {
            continue;
        }
        let Some(widget) = doc.objects.get(&widget_id).and_then(dict_of_object) else {
            continue;
        };
        if dict_name(doc, widget, b"Subtype").as_deref() != Some("Widget") {
            continue;
        }
        if let Some(top) = top_field_for_widget(doc, widget_id, widget) {
            if seen.insert(top) {
                tops.push(top);
            }
        }
    }
    tops
}

/// Rebuild `/AcroForm /Fields` from surviving widget annotations.
/// Returns how many top-level fields were written.
pub(crate) fn rebuild_acroform_fields(doc: &mut Ldoc) -> usize {
    let tops = collect_widget_top_fields(doc);
    let count = tops.len();
    set_acroform_fields(doc, &tops, true);
    count
}

// ---------------------------------------------------------------------------
// Cross-document page copying
// ---------------------------------------------------------------------------

/// Structural source objects that must never be copied as page content:
/// the catalog, page-tree nodes, and the structure-tree root.
pub(crate) fn structural_ids(doc: &Ldoc, page_ids_seed: &[ObjectId]) -> HashSet<ObjectId> {
    let mut out: HashSet<ObjectId> = HashSet::new();
    if let Some(id) = catalog_id(doc) {
        out.insert(id);
    }
    if let Ok(root) = root_pages_id(doc) {
        out.insert(root);
    }
    for page_id in page_ids_seed {
        let mut current = *page_id;
        let mut visited: HashSet<ObjectId> = HashSet::new();
        for _ in 0..MAX_WALK_DEPTH {
            if !visited.insert(current) {
                break;
            }
            let Ok(dict) = doc.get_dictionary(current) else {
                break;
            };
            match dict.get(b"Parent").and_then(lopdf::Object::as_reference) {
                Ok(parent) => {
                    out.insert(parent);
                    current = parent;
                }
                Err(_) => break,
            }
        }
    }
    out
}

/// Mutable state shared across one import operation.
pub(crate) struct CopyState<'a> {
    /// Source page object ids (selected for import).
    pub source_pages: &'a HashSet<ObjectId>,
    /// Source structural ids never to copy.
    pub structural: &'a HashSet<ObjectId>,
    /// Count of references dropped because their target was not imported.
    pub dropped: usize,
}

fn copy_dictionary(
    src: &Ldoc,
    dst: &mut Ldoc,
    dict: &Dictionary,
    mapping: &mut HashMap<ObjectId, ObjectId>,
    state: &mut CopyState<'_>,
    depth: usize,
) -> Result<Dictionary> {
    let mut new_dict = Dictionary::new();
    for (key, value) in dict {
        if key.as_slice() == b"P" {
            if let Ok(target) = value.as_reference() {
                if state.source_pages.contains(&target) {
                    match mapping.get(&target) {
                        Some(new_id) => {
                            new_dict.set(key.clone(), Object::Reference(*new_id));
                        }
                        None => state.dropped += 1,
                    }
                    continue;
                }
            }
        }
        if key.as_slice() == b"Parent" {
            if let Ok(target) = value.as_reference() {
                if state.structural.contains(&target) {
                    state.dropped += 1;
                    continue;
                }
                if let Ok(target_dict) = src.get_dictionary(target) {
                    let type_name = dict_name(src, target_dict, b"Type");
                    if matches!(
                        type_name.as_deref(),
                        Some("Pages" | "Catalog" | "StructTreeRoot")
                    ) {
                        state.dropped += 1;
                        continue;
                    }
                }
            }
        }
        let copied = copy_object(src, dst, value, mapping, state, depth + 1)?;
        new_dict.set(key.clone(), copied);
    }
    Ok(new_dict)
}

fn copy_object(
    src: &Ldoc,
    dst: &mut Ldoc,
    object: &Object,
    mapping: &mut HashMap<ObjectId, ObjectId>,
    state: &mut CopyState<'_>,
    depth: usize,
) -> Result<Object> {
    if depth > MAX_WALK_DEPTH {
        state.dropped += 1;
        return Ok(Object::Null);
    }
    match object {
        Object::Reference(old_id) => {
            if let Some(new_id) = mapping.get(old_id) {
                return Ok(Object::Reference(*new_id));
            }
            if state.source_pages.contains(old_id) || state.structural.contains(old_id) {
                state.dropped += 1;
                return Ok(Object::Null);
            }
            let new_id = allocate_id(dst)?;
            mapping.insert(*old_id, new_id);
            dst.objects.insert(new_id, Object::Null);
            let Some(raw) = src.objects.get(old_id).cloned() else {
                dst.objects.remove(&new_id);
                mapping.remove(old_id);
                state.dropped += 1;
                return Ok(Object::Null);
            };
            let copied = copy_object(src, dst, &raw, mapping, state, depth + 1)?;
            dst.objects.insert(new_id, copied);
            Ok(Object::Reference(new_id))
        }
        Object::Dictionary(dict) => {
            let copied = copy_dictionary(src, dst, dict, mapping, state, depth)?;
            Ok(Object::Dictionary(copied))
        }
        Object::Array(items) => {
            let mut copied = Vec::with_capacity(items.len());
            for item in items {
                copied.push(copy_object(src, dst, item, mapping, state, depth + 1)?);
            }
            Ok(Object::Array(copied))
        }
        Object::Stream(stream) => {
            let dict = copy_dictionary(src, dst, &stream.dict, mapping, state, depth)?;
            Ok(Object::Stream(lopdf::Stream::new(
                dict,
                stream.content.clone(),
            )))
        }
        other => Ok(other.clone()),
    }
}

/// Copy one source page (and everything it reaches) into `dst`.
pub(crate) fn copy_page(
    src: &Ldoc,
    dst: &mut Ldoc,
    src_page_id: ObjectId,
    dst_root: ObjectId,
    mapping: &mut HashMap<ObjectId, ObjectId>,
    state: &mut CopyState<'_>,
) -> Result<ObjectId> {
    let new_page_id = allocate_id(dst)?;
    mapping.insert(src_page_id, new_page_id);
    dst.objects.insert(new_page_id, Object::Null);

    let raw_page = src.objects.get(&src_page_id).cloned().ok_or_else(|| {
        unsupported("a selected page object is missing from the source".to_owned())
    })?;
    let page_dict = match &raw_page {
        Object::Dictionary(dict) => dict.clone(),
        _ => {
            return Err(unsupported(
                "a selected page object is not a dictionary".to_owned(),
            ));
        }
    };

    let mut new_dict = Dictionary::new();
    for (key, value) in &page_dict {
        if key.as_slice() == b"Parent" {
            continue;
        }
        let copied = copy_object(src, dst, value, mapping, state, 1)?;
        new_dict.set(key.clone(), copied);
    }
    // Materialise inheritable attributes the page itself lacks.
    if !new_dict.has(b"Resources") {
        if let Some(raw) = inherited_raw(src, src_page_id, b"Resources") {
            let copied = copy_object(src, dst, &raw, mapping, state, 1)?;
            new_dict.set(b"Resources", copied);
        }
    }
    for key in [&b"MediaBox"[..], b"CropBox"] {
        if !new_dict.has(key) {
            if let Some(raw) = inherited_raw(src, src_page_id, key) {
                if let Some(items) = resolved_array_owned(src, &raw) {
                    new_dict.set(key, Object::Array(items));
                }
            }
        }
    }
    if !new_dict.has(b"Rotate") {
        if let Some(raw) = inherited_raw(src, src_page_id, b"Rotate") {
            if let Some(value) = int_value(src, &raw) {
                new_dict.set(b"Rotate", Object::Integer(value));
            }
        }
    }
    if !new_dict.has(b"Type") {
        new_dict.set(b"Type", Object::Name(b"Page".to_vec()));
    }
    new_dict.set(b"Parent", Object::Reference(dst_root));
    dst.objects
        .insert(new_page_id, Object::Dictionary(new_dict));
    Ok(new_page_id)
}

/// Deduplicate page numbers, preserving first-seen order.
pub(crate) fn dedup_numbers(numbers: &[u32]) -> Vec<u32> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut out = Vec::new();
    for number in numbers {
        if seen.insert(*number) {
            out.push(*number);
        }
    }
    out
}
