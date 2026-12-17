//! Batch job model and validation.
//!
//! A [`BatchJobSpec`] describes one generic job: a verb, a list of input
//! groups (one group becomes one output item), a per-item argument template,
//! and output/report policy. The model is deliberately independent of any
//! feature domain and of both frontends: the runner executes each item by
//! launching the local `mpdfu` executable with an explicit argv (see
//! [`crate::runner`]), so any non-interactive verb becomes batchable without
//! editing this crate.
//!
//! # Argument template grammar
//!
//! The template is a list of tokens, never a command string. Each token is
//! appended to the child process argv as **one** element, so no shell and no
//! whitespace splitting is ever involved. A token that is *exactly* one of
//! `{input}`, `{stem}`, `{filename}`, `{dir}`, or `{index}` is expanded;
//! `{{` and `}}` in such a token produce literal braces. Every other token is
//! passed through byte-for-byte, which means a child verb's own placeholders
//! (for example `{page}` in a footer) keep working. Standalone `{input}`
//! expands to one argv element per input in the item; the runner places `--`
//! before those elements so a file name beginning with `-` stays positional
//! data and cannot become a flag.

use std::path::PathBuf;

use mpdfu_runtime::{MpdfuError, Result};

/// Every verb registered by the CLI grammar, used to reject typos in a job
/// specification before any work starts.
pub const ALL_VERBS: &[&str] = &[
    "inspect",
    "merge",
    "split",
    "extract",
    "rotate",
    "mix",
    "image2pdf",
    "scan",
    "convert",
    "ocr",
    "compress",
    "watermark",
    "header-footer",
    "page-numbers",
    "insert",
    "form",
    "redact",
    "encrypt",
    "decrypt",
    "permissions",
    "sign",
    "verify",
    "clear",
    "batch",
    "flatten",
    "langpack",
];

/// Verbs that run today with one input group per item (that is, every
/// implemented verb except the two multi-input page verbs).
///
/// Stub verbs are intentionally absent: a job that names one still runs and
/// records a per-item `unsupported` outcome with an actionable message, so
/// items come online automatically as the verbs are implemented.
pub const SINGLE_INPUT_VERBS: &[&str] = &[
    "inspect",
    "extract",
    "rotate",
    "split",
    "encrypt",
    "decrypt",
    "permissions",
    "watermark",
    "header-footer",
    "page-numbers",
    "insert",
    "flatten",
    "form",
    "sign",
    "verify",
    "clear",
];

/// Verbs whose one item may legitimately contain several input documents.
pub const MULTI_INPUT_VERBS: &[&str] = &["merge", "mix"];

/// Placeholder tokens the batch engine expands (as whole tokens only).
pub const PLACEHOLDERS: &[&str] = &["{input}", "{stem}", "{filename}", "{dir}", "{index}"];

/// Outcome of one batch item, mirroring the documented CLI vocabulary plus
/// `unsupported` for a registered verb that is not implemented in this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemStatus {
    /// Declared but not started (also used for items skipped after a stop).
    Pending,
    /// Currently running in a child process.
    Running,
    /// Completed and its outputs were committed.
    Ok,
    /// Failed; no output for this item was committed.
    Failed,
    /// Cancelled; in-flight partial outputs were removed.
    Cancelled,
    /// The verb is registered but not implemented in this build.
    Unsupported,
}

impl ItemStatus {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether this status ends an item's processing.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Ok | Self::Failed | Self::Cancelled | Self::Unsupported
        )
    }
}

/// Report file format requested alongside (or instead of) the JSON result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReportFormat {
    /// Structured JSON report (the default).
    Json,
    /// Human-readable summary text.
    Text,
}

impl ReportFormat {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
        }
    }
}

/// Where to write the local report, and in which format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSpec {
    /// Destination path (never uploaded or sent anywhere).
    pub path: PathBuf,
    /// Serialisation format.
    pub format: ReportFormat,
}

/// One batch item: one or more inputs that produce one set of outputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchItem {
    /// Input documents, in the order the child verb expects them.
    pub inputs: Vec<PathBuf>,
}

impl BatchItem {
    /// An item with a single input.
    #[must_use]
    pub fn single(path: impl Into<PathBuf>) -> Self {
        Self {
            inputs: vec![path.into()],
        }
    }

    /// Stem of the first input, used for deterministic output naming.
    #[must_use]
    pub fn stem(&self) -> String {
        self.inputs
            .first()
            .and_then(|path| path.file_stem())
            .map_or_else(
                || "item".to_owned(),
                |stem| stem.to_string_lossy().into_owned(),
            )
    }
}

/// Complete description of one batch job.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is an independent job policy flag"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchJobSpec {
    /// Verb to run for every item.
    pub verb: String,
    /// Items, in processing order.
    pub items: Vec<BatchItem>,
    /// Per-item argv template (see the module docs).
    pub arg_template: Vec<String>,
    /// Final output directory; when `None`, outputs go beside the first input.
    pub out_dir: Option<PathBuf>,
    /// Replace existing final outputs.
    pub overwrite: bool,
    /// Plan only: no output or report file is written.
    pub dry_run: bool,
    /// Stop after the first failed/unsupported item.
    pub stop_on_error: bool,
    /// Optional local report destination.
    pub report: Option<ReportSpec>,
    /// Explicit path to the `mpdfu` executable (tests and GUI discovery).
    pub cli_binary: Option<PathBuf>,
    /// Optional file whose existence requests cooperative cancellation.
    pub cancel_file: Option<PathBuf>,
    /// Normalise timestamps in child outputs.
    pub deterministic: bool,
    /// Suppress per-item progress chatter.
    pub quiet: bool,
}

impl BatchJobSpec {
    /// Minimal spec for `verb` with no items yet.
    #[must_use]
    pub fn new(verb: impl Into<String>) -> Self {
        Self {
            verb: verb.into(),
            items: Vec::new(),
            arg_template: Vec::new(),
            out_dir: None,
            overwrite: false,
            dry_run: false,
            stop_on_error: false,
            report: None,
            cli_binary: None,
            cancel_file: None,
            deterministic: false,
            quiet: false,
        }
    }

    /// Whether `verb` accepts several inputs in one item.
    #[must_use]
    pub fn is_multi_input(&self) -> bool {
        MULTI_INPUT_VERBS.contains(&self.verb.as_str())
    }

    /// Validate the specification before any process is started.
    ///
    /// # Errors
    /// `usage` (exit `2`) for an unknown verb, an empty job, empty input
    /// groups, a wrong input-group count for the verb, an empty argv token,
    /// or an unknown standalone placeholder. Missing input *files* are not a
    /// spec error: they become ordinary per-item failures so the default
    /// continue-on-error policy can process the rest of the job.
    pub fn validate(&self) -> Result<()> {
        if !ALL_VERBS.contains(&self.verb.as_str()) {
            return Err(MpdfuError::usage(format!(
                "unknown operation '{}' for a batch job",
                self.verb
            )));
        }
        if self.items.is_empty() {
            return Err(MpdfuError::usage("a batch job needs at least one --input"));
        }
        let expected = if self.is_multi_input() {
            1..=usize::MAX
        } else {
            1..=1
        };
        for (index, item) in self.items.iter().enumerate() {
            if !expected.contains(&item.inputs.len()) {
                return Err(MpdfuError::usage(format!(
                    "batch item {} has {} input(s); operation '{}' expects {}",
                    index + 1,
                    item.inputs.len(),
                    self.verb,
                    if self.is_multi_input() {
                        "one or more inputs in the same item (use --next-item to separate items)"
                    } else {
                        "exactly one input per item (use --next-item to separate items)"
                    }
                )));
            }
        }
        if let Some(position) = self
            .arg_template
            .iter()
            .position(|token| token == "{input}")
        {
            if position + 1 != self.arg_template.len() {
                return Err(MpdfuError::usage(
                    "the batch placeholder '{input}' must be the last argument token; \
                     it is followed by a -- terminator, so later flags would become inputs",
                ));
            }
        }
        for token in &self.arg_template {
            if token.is_empty() {
                return Err(MpdfuError::usage("batch --arg tokens must not be empty"));
            }
            if token.contains('\0') {
                return Err(MpdfuError::usage(
                    "batch --arg tokens must not contain NUL bytes",
                ));
            }
            if is_standalone_placeholder_token(token)
                && !PLACEHOLDERS.contains(&token.as_str())
                && token != "{{"
                && token != "}}"
            {
                return Err(MpdfuError::usage(format!(
                    "unknown batch placeholder '{token}'; allowed: {}",
                    PLACEHOLDERS.join(", ")
                )));
            }
            if token == "{" || token == "}" {
                return Err(MpdfuError::usage(format!(
                    "unbalanced brace in batch argument '{token}'"
                )));
            }
            if is_explicit_output_flag(token) {
                return Err(MpdfuError::usage(format!(
                    "batch templates must not set an explicit output path ('{token}'); \
                     use the verb's default naming so outputs stay in the batch staging area"
                )));
            }
        }
        Ok(())
    }

    /// Expand one template token into zero or more argv elements for `item`.
    ///
    /// A standalone `{input}` expands to all inputs of the item; every other
    /// token becomes exactly one element. Unknown standalone placeholders are
    /// rejected by [`Self::validate`], so this method only handles the
    /// documented set.
    #[must_use]
    pub fn expand_token(&self, token: &str, item: &BatchItem, index: usize) -> Vec<String> {
        match token {
            "{input}" => item
                .inputs
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            "{stem}" => vec![item.stem()],
            "{filename}" => vec![
                item.inputs
                    .first()
                    .and_then(|path| path.file_name())
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            ],
            "{dir}" => vec![
                item.inputs
                    .first()
                    .and_then(|input| input.parent())
                    .map_or_else(String::new, |dir| dir.to_string_lossy().into_owned()),
            ],
            "{index}" => vec![index.to_string()],
            "{{" => vec!["{".to_owned()],
            "}}" => vec!["}".to_owned()],
            other => vec![other.to_owned()],
        }
    }

    /// Deterministic file-name prefix for item `index` (one-based).
    ///
    /// Prefixing the child's own output name with a zero-padded index keeps
    /// outputs from identical stems in different directories distinct while
    /// preserving the child verb's suffix and extension.
    #[must_use]
    pub fn output_prefix(&self, index: usize, total: usize) -> String {
        let width = total.to_string().len().max(3);
        format!("{index:0width$}_")
    }
}

/// Whether a token consists solely of a brace group (the only tokens the
/// batch engine expands). Tokens with surrounding text are left for the
/// child verb so its own templates keep working.
fn is_standalone_placeholder_token(token: &str) -> bool {
    token.starts_with('{') && token.ends_with('}') && token.len() >= 2
}

/// Whether a token forces an explicit output path, which would bypass the
/// batch staging area and break atomic/cancellation guarantees.
fn is_explicit_output_flag(token: &str) -> bool {
    matches!(token, "--out" | "--data-out")
        || token.starts_with("--out=")
        || token.starts_with("--data-out=")
}

#[cfg(test)]
mod tests {
    use super::{BatchItem, BatchJobSpec, ItemStatus, ReportFormat};
    use std::path::PathBuf;

    #[test]
    fn valid_spec_and_token_expansion() {
        let mut spec = BatchJobSpec::new("rotate");
        spec.items.push(BatchItem::single("a.pdf"));
        spec.arg_template = vec!["--angle".to_owned(), "90".to_owned(), "{input}".to_owned()];
        assert!(spec.validate().is_ok());
        let item = &spec.items[0];
        assert_eq!(spec.expand_token("{input}", item, 1), vec!["a.pdf"]);
        assert_eq!(spec.expand_token("{stem}", item, 1), vec!["a"]);
        assert_eq!(spec.expand_token("{index}", item, 1), vec!["1"]);
        assert_eq!(
            spec.expand_token("--footer", item, 1),
            vec!["--footer".to_owned()]
        );
        assert_eq!(spec.output_prefix(2, 20), "002_");
        assert_eq!(ItemStatus::Ok.as_str(), "ok");
        assert_eq!(ReportFormat::Json.as_str(), "json");
    }

    #[test]
    fn invalid_specs_are_rejected_before_running() {
        let spec = BatchJobSpec::new("nope");
        assert!(spec.validate().is_err());
        let mut spec = BatchJobSpec::new("rotate");
        assert!(spec.validate().is_err(), "empty job");
        spec.items.push(BatchItem::single("a.pdf"));
        spec.items.push(BatchItem {
            inputs: vec![PathBuf::from("a.pdf"), PathBuf::from("b.pdf")],
        });
        assert!(spec.validate().is_err(), "two inputs for rotate");
        spec.items.pop();
        spec.arg_template.push("{bogus}".to_owned());
        assert!(spec.validate().is_err(), "unknown placeholder");
        spec.arg_template.clear();
        spec.arg_template
            .push("--footer {page} of {pages}".to_owned());
        assert!(spec.validate().is_ok(), "child placeholders are data");
    }

    #[test]
    fn multi_input_verbs_allow_grouped_items() {
        let mut spec = BatchJobSpec::new("merge");
        spec.items.push(BatchItem {
            inputs: vec![PathBuf::from("a.pdf"), PathBuf::from("b.pdf")],
        });
        assert!(spec.is_multi_input());
        assert!(spec.validate().is_ok());
        assert_eq!(
            spec.expand_token("{input}", &spec.items[0], 1),
            vec!["a.pdf".to_owned(), "b.pdf".to_owned()]
        );
    }
}
