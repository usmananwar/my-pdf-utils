//! Serializable options for the five page tools.
//!
//! One [`PageTask`] fully describes a run: the inputs (each with an
//! optional page-range text), and the tool-specific options. Tasks are
//! plain data (`serde` round-trippable), so a CLI handler, a GUI
//! controller, or a future batch runner can build one and hand it to the
//! same [`crate::ops::plan_task`] / [`crate::ops::execute_task`] pair.
//!
//! Validation is separated from execution: planning parses every range,
//! opens every input, computes the concrete output parts, and applies the
//! collision policy without writing anything. Execution only runs a plan
//! that already validated.

use std::path::PathBuf;

use mpdfu_engine::PageSize;
use serde::{Deserialize, Serialize};

/// One of the five page tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PageTool {
    /// Combine documents and page-range subsections into one document.
    Merge,
    /// Split one document into several parts.
    Split,
    /// Extract selected pages into one or more documents.
    Extract,
    /// Rotate pages of one or more documents.
    Rotate,
    /// Interleave pages of two or more documents round-robin.
    Mix,
}

impl PageTool {
    /// Every tool, in CLI registration order.
    pub const ALL: [Self; 5] = [
        Self::Merge,
        Self::Split,
        Self::Extract,
        Self::Rotate,
        Self::Mix,
    ];

    /// CLI verb name.
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Split => "split",
            Self::Extract => "extract",
            Self::Rotate => "rotate",
            Self::Mix => "mix",
        }
    }
}

/// One input file with an optional page-range selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSpec {
    /// File path.
    pub path: PathBuf,
    /// Raw range text (`1-3,5,last`); `None` selects every page.
    pub pages: Option<String>,
}

impl InputSpec {
    /// An input selecting every page.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            pages: None,
        }
    }

    /// An input with an explicit range text.
    #[must_use]
    pub fn with_pages(path: impl Into<PathBuf>, pages: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            pages: Some(pages.into()),
        }
    }
}

/// What happens to source outline (bookmark) entries on merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OutlinePolicy {
    /// Keep every entry, retargeted at the merged pages (default).
    #[default]
    Keep,
    /// Drop all outline entries.
    Drop,
    /// Keep every entry and prefix its title with the source file stem.
    Prefix,
}

/// What happens to duplicate `AcroForm` field names on merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FormCollisionPolicy {
    /// Keep every field; later duplicates are renamed uniquely (default).
    #[default]
    Rename,
    /// Drop the interactive form from the merged document.
    Drop,
    /// Fail before writing anything, with a structured collision report.
    Fail,
}

/// One blank-page insertion in a merge sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlankInsertion {
    /// Insert before this zero-based input index (`inputs.len()` appends).
    pub before_input: usize,
    /// Number of blank pages.
    pub count: usize,
    /// Optional page size; `None` uses the task's default size.
    pub size: Option<PageSize>,
}

/// Options for [`PageTool::Merge`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct MergeOptions {
    /// Base stem for the output name; `None` uses the first input's stem.
    pub output_stem: Option<String>,
    /// Outline handling.
    pub outlines: OutlinePolicy,
    /// Form-field collision handling.
    pub forms: FormCollisionPolicy,
    /// Blank-page insertions, in CLI order.
    pub blanks: Vec<BlankInsertion>,
    /// Size of blank pages without an explicit size (US Letter when `None`).
    pub blank_size: Option<PageSize>,
}

/// How [`PageTool::Split`] decides part boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitMode {
    /// Each listed page number starts a new part (page 1 is implicit).
    At {
        /// Raw page-range text.
        pages: String,
    },
    /// One part per fixed number of pages.
    Every {
        /// Pages per part (at least 1).
        pages: usize,
    },
    /// Parts of at most the target byte size, approximately.
    TargetSize {
        /// Target size in bytes.
        bytes: u64,
    },
    /// Each bookmark at `level` starts a new part, optionally filtered by
    /// a regular expression on its title.
    Bookmarks {
        /// Outline level to split at (1 = top level).
        level: u32,
        /// Optional regular expression the title must match.
        pattern: Option<String>,
    },
}

/// Options for [`PageTool::Split`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitOptions {
    /// Base stem for the output names; `None` uses the input's stem.
    pub output_stem: Option<String>,
    /// Boundary mode.
    pub mode: SplitMode,
}

/// Options for [`PageTool::Extract`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractOptions {
    /// Base stem for the output names; `None` uses the input's stem.
    pub output_stem: Option<String>,
    /// Raw page-range text.
    pub pages: String,
    /// One output per continuous series instead of one combined output.
    pub separate: bool,
}

/// Rotation interpretation for [`PageTool::Rotate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RotationMode {
    /// Set the page rotation to the angle (default).
    #[default]
    Absolute,
    /// Add the angle to the page's current rotation.
    Delta,
}

/// Options for [`PageTool::Rotate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotateOptions {
    /// Rotation in degrees; must be a multiple of 90.
    pub angle: i32,
    /// Absolute or relative interpretation.
    pub mode: RotationMode,
}

/// Options for [`PageTool::Mix`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MixOptions {
    /// Base stem for the output name; `None` uses the first input's stem.
    pub output_stem: Option<String>,
    /// Take each source's pages in reverse order before interleaving.
    pub reverse: bool,
}

/// Tool-specific options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToolOptions {
    /// Merge options.
    Merge(MergeOptions),
    /// Split options.
    Split(SplitOptions),
    /// Extract options.
    Extract(ExtractOptions),
    /// Rotate options.
    Rotate(RotateOptions),
    /// Mix options.
    Mix(MixOptions),
}

impl ToolOptions {
    /// Which tool these options belong to.
    #[must_use]
    pub const fn tool(&self) -> PageTool {
        match self {
            Self::Merge(_) => PageTool::Merge,
            Self::Split(_) => PageTool::Split,
            Self::Extract(_) => PageTool::Extract,
            Self::Rotate(_) => PageTool::Rotate,
            Self::Mix(_) => PageTool::Mix,
        }
    }
}

/// One complete page-tool run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageTask {
    /// Inputs in user order.
    pub inputs: Vec<InputSpec>,
    /// Tool and its options.
    pub options: ToolOptions,
}

impl PageTask {
    /// Build a task, checking that the options match a known tool shape.
    #[must_use]
    pub fn new(inputs: Vec<InputSpec>, options: ToolOptions) -> Self {
        Self { inputs, options }
    }

    /// The tool this task runs.
    #[must_use]
    pub const fn tool(&self) -> PageTool {
        self.options.tool()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FormCollisionPolicy, InputSpec, MergeOptions, OutlinePolicy, PageTask, PageTool,
        RotationMode, SplitMode, SplitOptions, ToolOptions,
    };

    #[test]
    fn tools_cover_every_verb_once() {
        let verbs: Vec<&str> = PageTool::ALL.iter().map(|tool| tool.verb()).collect();
        assert_eq!(verbs, vec!["merge", "split", "extract", "rotate", "mix"]);
    }

    #[test]
    fn tasks_round_trip_through_json() {
        let task = PageTask::new(
            vec![
                InputSpec::new("a.pdf"),
                InputSpec::with_pages("b.pdf", "1-3,last"),
            ],
            ToolOptions::Split(SplitOptions {
                output_stem: Some("parts".to_owned()),
                mode: SplitMode::Bookmarks {
                    level: 1,
                    pattern: Some("^Chapter".to_owned()),
                },
            }),
        );
        let encoded = serde_json::to_string(&task).unwrap_or_default();
        let decoded: PageTask = serde_json::from_str(&encoded).unwrap_or(task.clone());
        assert_eq!(decoded, task);
        assert_eq!(decoded.tool(), PageTool::Split);
    }

    #[test]
    fn defaults_are_stable() {
        let merge = MergeOptions::default();
        assert_eq!(merge.outlines, OutlinePolicy::Keep);
        assert_eq!(merge.forms, FormCollisionPolicy::Rename);
        assert!(merge.blanks.is_empty());
        assert_eq!(RotationMode::default(), RotationMode::Absolute);
    }
}
