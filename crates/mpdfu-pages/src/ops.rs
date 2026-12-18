//! Shared page-tool operations: validation, planning, and execution.
//!
//! Every frontend (CLI handler, GUI controller, future batch runner)
//! builds a serializable [`PageTask`] and calls the same two functions:
//!
//! - [`plan_task`] validates the task against the real inputs: it opens
//!   every document with the operation password, parses page ranges,
//!   computes the concrete output parts, and applies the naming and
//!   collision policy. It writes nothing, so it doubles as the dry-run
//!   description.
//! - [`execute_task`] plans first and then performs the operation,
//!   reporting progress and honouring cooperative cancellation through
//!   a [`ProgressObserver`]. Outputs are written through the runtime
//!   atomic-write API; multi-part outputs are rolled back when a later
//!   part fails or the run is cancelled.
//!
//! The CLI and the GUI therefore share one implementation and produce
//! the same documents for the same options.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use mpdfu_engine::{Document, OutlineEntry, PageSize, PdfEngine};
use mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP;
use mpdfu_runtime::naming::{Operation, output_path, output_path_with_base};
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};

use crate::options::{
    BlankInsertion, FormCollisionPolicy, InputSpec, MergeOptions, MixOptions, OutlinePolicy,
    PageTask, PageTool, RotateOptions, RotationMode, SplitMode, ToolOptions,
};
use crate::range::{continuous_series, parse_page_range};

/// Cooperative progress and cancellation hook.
///
/// Implementations must be cheap: the operations call [`Self::progress`]
/// once per output part or page group and poll [`Self::is_cancelled`]
/// between parts. A cancelled run returns [`MpdfuError::Cancelled`]
/// (exit 8) after rolling back outputs it created in this run.
pub trait ProgressObserver {
    /// Report progress: `done` of `total` units, with a short status.
    fn progress(&mut self, done: u32, total: u32, message: &str);

    /// Whether the caller asked to stop.
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Observer that ignores everything (headless and test default).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopObserver;

impl ProgressObserver for NoopObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
}

/// One page of a planned output, in output order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedPage {
    /// A page from input `input` (zero-based index into the task inputs).
    Source {
        /// Input index.
        input: usize,
        /// 1-based page in that input.
        page: u32,
    },
    /// A blank page invented by the operation.
    Blank,
}

impl PlannedPage {
    fn source(&self) -> Option<(usize, u32)> {
        match self {
            Self::Source { input, page } => Some((*input, *page)),
            Self::Blank => None,
        }
    }
}

/// One planned output document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartPlan {
    /// Destination path.
    pub output: PathBuf,
    /// Pages in output order.
    pub pages: Vec<PlannedPage>,
    /// Short human description.
    pub description: String,
}

impl PartPlan {
    /// Number of source (non-blank) pages.
    #[must_use]
    pub fn source_count(&self) -> u32 {
        self.pages
            .iter()
            .filter(|page| page.source().is_some())
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// Number of blank pages.
    #[must_use]
    pub fn blank_count(&self) -> u32 {
        self.pages
            .iter()
            .filter(|page| matches!(page, PlannedPage::Blank))
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }
}

/// Validated, write-free description of a task run.
#[derive(Debug, Clone)]
pub struct TaskPlan {
    /// Tool being run.
    pub tool: PageTool,
    /// Input paths, in task order.
    pub inputs: Vec<PathBuf>,
    /// Output parts in creation order.
    pub parts: Vec<PartPlan>,
    /// Human-readable notes gathered while planning.
    pub warnings: Vec<String>,
    /// Mode name for reports (`merge`, `at`, `every`, `target-size`, …).
    pub mode: &'static str,
    /// Target size in bytes for size-based splits.
    pub target_size: Option<u64>,
    /// Documented approximation note for size-based splits.
    pub slack_note: Option<String>,
}

impl TaskPlan {
    /// Planned output paths.
    #[must_use]
    pub fn outputs(&self) -> Vec<PathBuf> {
        self.parts.iter().map(|part| part.output.clone()).collect()
    }

    /// Structured description for JSON output and dry runs.
    #[must_use]
    pub fn data(&self) -> serde_json::Value {
        let parts: Vec<serde_json::Value> = self
            .parts
            .iter()
            .map(|part| {
                serde_json::json!({
                    "output": part.output.display().to_string(),
                    "page_count": part.pages.len(),
                    "source_pages": part.source_count(),
                    "blank_pages": part.blank_count(),
                    "description": part.description,
                })
            })
            .collect();
        serde_json::json!({
            "tool": self.tool.verb(),
            "mode": self.mode,
            "target_size_bytes": self.target_size,
            "outputs": parts,
            "warnings": self.warnings,
        })
    }
}

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn open_documents(inputs: &[InputSpec], context: &OperationContext) -> Result<Vec<Document>> {
    let password = context.password_text();
    let engine = PdfEngine::new();
    inputs
        .iter()
        .map(|input| engine.open(&input.path, password.as_deref()))
        .collect()
}

fn selection(input: &InputSpec, document: &Document) -> Result<Vec<u32>> {
    match &input.pages {
        Some(text) => parse_page_range(text, document.page_count()),
        None => Ok((1..=document.page_count()).collect()),
    }
}

fn extension_of(path: &Path) -> Result<String> {
    path.extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .ok_or_else(|| {
            usage(format!(
                "input '{}' has no file extension; cannot derive an output name",
                path.display()
            ))
        })
}

fn require_one_input(task: &PageTask) -> Result<&InputSpec> {
    match task.inputs.as_slice() {
        [input] => Ok(input),
        [] => Err(usage(format!(
            "{} requires an input file",
            task.tool().verb()
        ))),
        _ => Err(usage(format!(
            "{} works on exactly one input file; got {}",
            task.tool().verb(),
            task.inputs.len()
        ))),
    }
}

/// Plan one output path for a single-input operation.
fn plan_single_output(
    context: &OperationContext,
    input: &Path,
    operation: Operation,
    base_stem: Option<&str>,
) -> Result<PathBuf> {
    if let Some(stem) = base_stem {
        if stem.trim().is_empty() {
            return Err(usage("output stem must not be empty"));
        }
    }
    let path = match base_stem {
        Some(stem) => {
            // With an explicit stem the runtime helper has no input to sit
            // beside, so place the output next to the input unless
            // --out-dir overrides it - same policy as the input-stem case.
            let out_dir = context
                .out_dir
                .clone()
                .or_else(|| input.parent().map(Path::to_path_buf));
            output_path_with_base(stem, &extension_of(input)?, &operation, out_dir.as_deref())?
        }
        None => output_path(input, &operation, context.out_dir.as_deref())?,
    };
    context.ensure_output_not_input(input, &path)?;
    context.ensure_output_writable(&path)
}

fn check_duplicate_outputs(parts: &[PartPlan]) -> Result<()> {
    let mut seen: HashSet<&Path> = HashSet::new();
    for part in parts {
        if !seen.insert(part.output.as_path()) {
            return Err(MpdfuError::output_collision_with_remedy(
                &part.output,
                "two planned outputs share this path; choose a different --out-dir or input order",
            ));
        }
    }
    Ok(())
}

fn check_all_outputs(
    parts: &[PartPlan],
    context: &OperationContext,
    inputs: &[PathBuf],
) -> Result<()> {
    for part in parts {
        for input in inputs {
            context.ensure_output_not_input(input, &part.output)?;
        }
        context.ensure_output_writable(&part.output)?;
    }
    check_duplicate_outputs(parts)
}

/// One run of consecutive pages from the same input, with no repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PageRun {
    input: usize,
    pages: Vec<u32>,
}

fn page_runs(sequence: &[PlannedPage]) -> Vec<PageRun> {
    let mut runs: Vec<PageRun> = Vec::new();
    for page in sequence {
        let Some((input, number)) = page.source() else {
            continue;
        };
        match runs.last_mut() {
            Some(run) if run.input == input && !run.pages.contains(&number) => {
                run.pages.push(number);
            }
            _ => runs.push(PageRun {
                input,
                pages: vec![number],
            }),
        }
    }
    runs
}

/// Map each source page to its first 1-based position in the planned
/// output sequence (used to retarget outline entries).
fn position_map(sequence: &[PlannedPage]) -> HashMap<(usize, u32), u32> {
    let mut map: HashMap<(usize, u32), u32> = HashMap::new();
    for (index, page) in sequence.iter().enumerate() {
        if let Some(key) = page.source() {
            let position = u32::try_from(index + 1).unwrap_or(u32::MAX);
            map.entry(key).or_insert(position);
        }
    }
    map
}

/// Final page order after inserting blank pages into a source-only
/// sequence: source entries keep their order, blanks fill their slots.
fn order_with_blanks(sequence: &[PlannedPage]) -> Vec<u32> {
    let real_count = sequence
        .iter()
        .filter(|page| page.source().is_some())
        .count();
    let mut next_real = 1u32;
    let mut next_blank = 1u32;
    sequence
        .iter()
        .map(|page| match page {
            PlannedPage::Source { .. } => {
                let number = next_real;
                next_real = next_real.saturating_add(1);
                number
            }
            PlannedPage::Blank => {
                let number = u32::try_from(real_count)
                    .unwrap_or(u32::MAX)
                    .saturating_add(next_blank);
                next_blank = next_blank.saturating_add(1);
                number
            }
        })
        .collect()
}

fn plan_merge(
    task: &PageTask,
    options: &MergeOptions,
    context: &OperationContext,
) -> Result<TaskPlan> {
    let documents = open_documents(&task.inputs, context)?;
    let mut selections: Vec<Vec<u32>> = Vec::with_capacity(documents.len());
    for (input, document) in task.inputs.iter().zip(&documents) {
        selections.push(selection(input, document)?);
    }
    let mut blanks_at: Vec<Vec<&BlankInsertion>> = vec![Vec::new(); task.inputs.len() + 1];
    for blank in &options.blanks {
        if blank.before_input > task.inputs.len() {
            return Err(usage(format!(
                "blank pages can only be inserted before an input index up to {}",
                task.inputs.len()
            )));
        }
        if blank.count == 0 {
            return Err(usage("--blank-pages requires a count of at least 1"));
        }
        blanks_at[blank.before_input].push(blank);
    }
    let mut sequence: Vec<PlannedPage> = Vec::new();
    for (position, blanks) in blanks_at.iter().enumerate() {
        for blank in blanks {
            for _ in 0..blank.count {
                sequence.push(PlannedPage::Blank);
            }
        }
        if let Some(pages) = selections.get(position) {
            for page in pages {
                sequence.push(PlannedPage::Source {
                    input: position,
                    page: *page,
                });
            }
        }
    }
    let output = plan_single_output(
        context,
        &task.inputs[0].path,
        Operation::Merge,
        options.output_stem.as_deref(),
    )?;
    let parts = vec![PartPlan {
        output,
        description: format!(
            "merge of {} input(s): {} source page(s) + {} blank page(s)",
            task.inputs.len(),
            sequence
                .iter()
                .filter(|page| page.source().is_some())
                .count(),
            sequence
                .iter()
                .filter(|page| matches!(page, PlannedPage::Blank))
                .count(),
        ),
        pages: sequence,
    }];
    check_all_outputs(
        &parts,
        context,
        &task
            .inputs
            .iter()
            .map(|input| input.path.clone())
            .collect::<Vec<_>>(),
    )?;
    let mut warnings = Vec::new();
    if task.inputs.len() > 1 {
        warnings.push(format!(
            "the output keeps the first input's document information; metadata from the other {} input(s) is not merged",
            task.inputs.len() - 1
        ));
    }
    Ok(TaskPlan {
        tool: PageTool::Merge,
        inputs: task.inputs.iter().map(|input| input.path.clone()).collect(),
        parts,
        warnings,
        mode: "merge",
        target_size: None,
        slack_note: None,
    })
}

fn plan_mix(task: &PageTask, options: &MixOptions, context: &OperationContext) -> Result<TaskPlan> {
    if task.inputs.len() < 2 {
        return Err(usage("mix requires at least two input files to interleave"));
    }
    let documents = open_documents(&task.inputs, context)?;
    let mut selections: Vec<Vec<u32>> = Vec::with_capacity(documents.len());
    for (input, document) in task.inputs.iter().zip(&documents) {
        let mut pages = selection(input, document)?;
        if options.reverse {
            pages.reverse();
        }
        selections.push(pages);
    }
    let longest = selections.iter().map(Vec::len).max().unwrap_or(0);
    let mut sequence: Vec<PlannedPage> = Vec::new();
    for round in 0..longest {
        for (input, pages) in selections.iter().enumerate() {
            if let Some(page) = pages.get(round) {
                sequence.push(PlannedPage::Source { input, page: *page });
            }
        }
    }
    let output = plan_single_output(
        context,
        &task.inputs[0].path,
        Operation::Mix,
        options.output_stem.as_deref(),
    )?;
    let parts = vec![PartPlan {
        output,
        description: format!(
            "mix of {} input(s): {} page(s){}",
            task.inputs.len(),
            sequence.len(),
            if options.reverse {
                " in reverse order"
            } else {
                ""
            }
        ),
        pages: sequence,
    }];
    check_all_outputs(
        &parts,
        context,
        &task
            .inputs
            .iter()
            .map(|input| input.path.clone())
            .collect::<Vec<_>>(),
    )?;
    let mut warnings = Vec::new();
    if task.inputs.len() > 1 {
        warnings.push(
            "the output keeps the first input's document information; metadata from the other input(s) is not merged"
                .to_owned(),
        );
    }
    Ok(TaskPlan {
        tool: PageTool::Mix,
        inputs: task.inputs.iter().map(|input| input.path.clone()).collect(),
        parts,
        warnings,
        mode: if options.reverse {
            "reverse"
        } else {
            "natural"
        },
        target_size: None,
        slack_note: None,
    })
}

fn plan_extract(
    task: &PageTask,
    options: &crate::options::ExtractOptions,
    context: &OperationContext,
) -> Result<TaskPlan> {
    let input = require_one_input(task)?;
    let document = PdfEngine::new().open(&input.path, context.password_text().as_deref())?;
    let pages = parse_page_range(&options.pages, document.page_count())?;
    let series = if options.separate {
        continuous_series(&pages)
    } else {
        let unique: HashSet<u32> = pages.iter().copied().collect();
        if unique.len() != pages.len() {
            return Err(usage(
                "extract: page numbers must not repeat when combining into one output; use --separate or remove duplicates",
            ));
        }
        vec![pages]
    };
    let mut parts = Vec::with_capacity(series.len());
    for (index, part_pages) in series.iter().enumerate() {
        let part_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let output = plan_single_output(
            context,
            &input.path,
            Operation::Extract { part: part_number },
            options.output_stem.as_deref(),
        )?;
        parts.push(PartPlan {
            output,
            description: format!("pages {part_pages:?} of {}", input.path.display()),
            pages: part_pages
                .iter()
                .map(|page| PlannedPage::Source {
                    input: 0,
                    page: *page,
                })
                .collect(),
        });
    }
    check_all_outputs(&parts, context, &[input.path.clone()])?;
    Ok(TaskPlan {
        tool: PageTool::Extract,
        inputs: vec![input.path.clone()],
        parts,
        warnings: Vec::new(),
        mode: if options.separate {
            "separate"
        } else {
            "single"
        },
        target_size: None,
        slack_note: None,
    })
}

/// Estimated standalone size of one page, used as its size weight.
///
/// The engine reads the page's content streams directly instead of cloning
/// and serialising the whole source document for every page. That keeps a
/// 500 MB split linear in page count; see `Document::page_weight_bytes`.
fn page_weight(document: &Document, page: u32) -> Result<u64> {
    document.page_weight_bytes(page)
}

fn size_parts(weights: &[u64], target: u64) -> Vec<Vec<u32>> {
    let mut parts: Vec<Vec<u32>> = Vec::new();
    let mut current: Vec<u32> = Vec::new();
    let mut sum: u64 = 0;
    for (index, weight) in weights.iter().enumerate() {
        let page = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if !current.is_empty() && sum.saturating_add(*weight) > target {
            parts.push(std::mem::take(&mut current));
            sum = 0;
        }
        current.push(page);
        sum = sum.saturating_add(*weight);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

/// Boundary computation result for one split mode.
struct SplitPlanSpec {
    page_lists: Vec<Vec<u32>>,
    mode: &'static str,
    target: Option<u64>,
    slack: Option<String>,
}

#[allow(
    clippy::too_many_lines,
    reason = "one match arm per documented split mode, kept together for clarity"
)]
fn split_page_lists(document: &Document, mode: &SplitMode) -> Result<SplitPlanSpec> {
    let count = document.page_count();
    match mode {
        SplitMode::At { pages } => {
            let starts: HashSet<u32> = parse_page_range(pages, count)?.into_iter().collect();
            let mut parts: Vec<Vec<u32>> = Vec::new();
            for page in 1..=count {
                if starts.contains(&page) || parts.is_empty() {
                    parts.push(Vec::new());
                }
                if let Some(current) = parts.last_mut() {
                    current.push(page);
                }
            }
            Ok(SplitPlanSpec {
                page_lists: parts,
                mode: "at",
                target: None,
                slack: None,
            })
        }
        SplitMode::Every { pages } => {
            if *pages == 0 {
                return Err(usage("--every requires at least 1 page per part"));
            }
            let per_part = u32::try_from(*pages).unwrap_or(u32::MAX);
            let mut parts: Vec<Vec<u32>> = Vec::new();
            let mut current: Vec<u32> = Vec::new();
            for page in 1..=count {
                current.push(page);
                if current.len() >= per_part as usize {
                    parts.push(std::mem::take(&mut current));
                }
            }
            if !current.is_empty() {
                parts.push(current);
            }
            Ok(SplitPlanSpec {
                page_lists: parts,
                mode: "every",
                target: None,
                slack: None,
            })
        }
        SplitMode::TargetSize { bytes } => {
            if *bytes == 0 {
                return Err(usage("--target-size requires a positive size"));
            }
            let mut weights: Vec<u64> = Vec::with_capacity(count as usize);
            for page in 1..=count {
                weights.push(page_weight(document, page)?);
            }
            let parts = size_parts(&weights, *bytes);
            let slack = "size mode is approximate: each part is filled until adding the next page would exceed the target; \
                 a single page larger than the target forms its own part (smallest-page slack). Weights are estimated from \
                 each page's content streams; large shared objects are excluded because cloning them once per page made \
                 500 MB splits prohibitively slow"
                .to_owned();
            Ok(SplitPlanSpec {
                page_lists: parts,
                mode: "target-size",
                target: Some(*bytes),
                slack: Some(slack),
            })
        }
        SplitMode::Bookmarks { level, pattern } => {
            if *level == 0 {
                return Err(usage("--bookmark-level starts at 1"));
            }
            let matcher = match pattern {
                Some(text) => {
                    let regex = regex::Regex::new(text).map_err(|err| {
                        usage(format!("invalid --bookmark-regex '{text}': {err}"))
                    })?;
                    Some(regex)
                }
                None => None,
            };
            let info = document.inspect();
            let mut starts: Vec<u32> = info
                .outlines
                .iter()
                .filter(|entry| entry.level == *level)
                .filter(|entry| match (&matcher, entry.page_number) {
                    (_, None) => false,
                    (Some(regex), Some(_)) => regex.is_match(&entry.title),
                    (None, Some(_)) => true,
                })
                .filter_map(|entry| entry.page_number)
                .collect();
            starts.sort_unstable();
            starts.dedup();
            if starts.is_empty() {
                return Err(usage(format!(
                    "no bookmark at level {level}{} starts a part; the document has {} bookmark(s)",
                    if matcher.is_some() {
                        " matching the filter"
                    } else {
                        ""
                    },
                    info.outlines.len()
                )));
            }
            let start_set: HashSet<u32> = starts.iter().copied().collect();
            let mut parts: Vec<Vec<u32>> = Vec::new();
            for page in 1..=count {
                if start_set.contains(&page) || parts.is_empty() {
                    parts.push(Vec::new());
                }
                if let Some(current) = parts.last_mut() {
                    current.push(page);
                }
            }
            Ok(SplitPlanSpec {
                page_lists: parts,
                mode: "bookmarks",
                target: None,
                slack: None,
            })
        }
    }
}

fn plan_split(
    task: &PageTask,
    options: &crate::options::SplitOptions,
    context: &OperationContext,
) -> Result<TaskPlan> {
    let input = require_one_input(task)?;
    let document = PdfEngine::new().open(&input.path, context.password_text().as_deref())?;
    let SplitPlanSpec {
        page_lists,
        mode,
        target,
        slack,
    } = split_page_lists(&document, &options.mode)?;
    let mut parts = Vec::with_capacity(page_lists.len());
    for (index, pages) in page_lists.iter().enumerate() {
        let part_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let output = plan_single_output(
            context,
            &input.path,
            Operation::Split { part: part_number },
            options.output_stem.as_deref(),
        )?;
        parts.push(PartPlan {
            output,
            description: format!("pages {pages:?} of {}", input.path.display()),
            pages: pages
                .iter()
                .map(|page| PlannedPage::Source {
                    input: 0,
                    page: *page,
                })
                .collect(),
        });
    }
    check_all_outputs(&parts, context, &[input.path.clone()])?;
    Ok(TaskPlan {
        tool: PageTool::Split,
        inputs: vec![input.path.clone()],
        parts,
        warnings: Vec::new(),
        mode,
        target_size: target,
        slack_note: slack,
    })
}

fn plan_rotate(
    task: &PageTask,
    options: &RotateOptions,
    context: &OperationContext,
) -> Result<TaskPlan> {
    if task.inputs.is_empty() {
        return Err(usage("rotate requires at least one input file"));
    }
    if options.angle % 90 != 0 {
        return Err(usage(format!(
            "--angle must be a multiple of 90 (0, 90, 180, 270), got {}",
            options.angle
        )));
    }
    let documents = open_documents(&task.inputs, context)?;
    let mut seen_inputs: HashSet<&Path> = HashSet::new();
    let mut parts = Vec::new();
    for (index, (input, document)) in task.inputs.iter().zip(&documents).enumerate() {
        if !seen_inputs.insert(input.path.as_path()) {
            continue;
        }
        let pages = selection(input, document)?;
        let output = plan_single_output(context, &input.path, Operation::Rotate, None)?;
        parts.push(PartPlan {
            output,
            description: format!(
                "{} page(s) of {} rotated {} degrees ({})",
                pages.len(),
                input.path.display(),
                options.angle,
                match options.mode {
                    RotationMode::Absolute => "absolute",
                    RotationMode::Delta => "relative",
                }
            ),
            pages: pages
                .into_iter()
                .map(|page| PlannedPage::Source { input: index, page })
                .collect(),
        });
    }
    check_all_outputs(
        &parts,
        context,
        &task
            .inputs
            .iter()
            .map(|input| input.path.clone())
            .collect::<Vec<_>>(),
    )?;
    Ok(TaskPlan {
        tool: PageTool::Rotate,
        inputs: task.inputs.iter().map(|input| input.path.clone()).collect(),
        parts,
        warnings: Vec::new(),
        mode: match options.mode {
            RotationMode::Absolute => "absolute",
            RotationMode::Delta => "delta",
        },
        target_size: None,
        slack_note: None,
    })
}

/// Validate `task` against its inputs without touching any output.
///
/// # Errors
/// Usage errors for bad arguments, engine errors for unreadable,
/// password-protected, or unsupported inputs, and the output-collision
/// category when a planned output already exists without overwrite.
pub fn plan_task(task: &PageTask, context: &OperationContext) -> Result<TaskPlan> {
    if task.inputs.is_empty() {
        return Err(usage(format!(
            "{} requires at least one input file",
            task.tool().verb()
        )));
    }
    match &task.options {
        ToolOptions::Merge(options) => plan_merge(task, options, context),
        ToolOptions::Split(options) => plan_split(task, options, context),
        ToolOptions::Extract(options) => plan_extract(task, options, context),
        ToolOptions::Rotate(options) => plan_rotate(task, options, context),
        ToolOptions::Mix(options) => plan_mix(task, options, context),
    }
}

fn write_options(context: &OperationContext) -> mpdfu_runtime::atomic_io::WriteOptions {
    if context.overwrite {
        mpdfu_runtime::atomic_io::WriteOptions::default().overwrite()
    } else {
        mpdfu_runtime::atomic_io::WriteOptions::default()
    }
}

fn bytes_of(path: &Path) -> Result<u64> {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .map_err(MpdfuError::Io)
}

/// Tracks files written by one multi-part run so a later failure or a
/// cancellation can remove the parts this run created.
#[derive(Debug, Default)]
struct WriteJournal {
    entries: Vec<(PathBuf, bool)>,
}

impl WriteJournal {
    fn record(&mut self, path: &Path) {
        self.entries.push((path.to_path_buf(), path.exists()));
    }

    /// Remove outputs that did not exist before this run. A path that
    /// existed before (overwrite) cannot be restored, so it is left as
    /// the complete new file.
    fn rollback(&mut self) {
        for (path, existed) in self.entries.drain(..).rev() {
            if !existed {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn written(&self) -> Vec<PathBuf> {
        self.entries.iter().map(|(path, _)| path.clone()).collect()
    }
}

fn check_cancel(observer: &dyn ProgressObserver, tool: PageTool) -> Result<()> {
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled(tool.verb()));
    }
    Ok(())
}

fn dry_run_outcome(plan: &TaskPlan) -> CommandOutcome {
    let outputs = plan.outputs();
    let mut detail = String::new();
    for part in &plan.parts {
        let _ = writeln!(
            detail,
            "would write {}: {}",
            part.output.display(),
            part.description
        );
    }
    CommandOutcome::new(format!(
        "dry-run: {} output(s) planned for {}",
        outputs.len(),
        plan.tool.verb()
    ))
    .inputs(plan.inputs.clone())
    .outputs(outputs)
    .warning("dry-run: no files were written")
    .detail(detail)
    .data(serde_json::json!({
        "dry_run": true,
        "plan": plan.data(),
    }))
}

fn combined_outcome(
    plan: &TaskPlan,
    summary_warnings: &[String],
    extra: &serde_json::Value,
    summary: &str,
    detail: &str,
) -> CommandOutcome {
    let mut outcome = CommandOutcome::new(summary)
        .inputs(plan.inputs.clone())
        .outputs(plan.outputs())
        .detail(detail.to_owned())
        .data(serde_json::json!({
            "tool": plan.tool.verb(),
            "mode": plan.mode,
            "outputs": plan.outputs().iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
            "result": extra,
        }));
    for warning in plan.warnings.iter().chain(summary_warnings) {
        outcome = outcome.warning(warning.clone());
    }
    outcome
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "shared linear executor for the two combined-document tools"
)]
fn execute_combined(
    task: &PageTask,
    plan: &TaskPlan,
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
    outlines: OutlinePolicy,
    forms: FormCollisionPolicy,
) -> Result<CommandOutcome> {
    let tool = task.tool();
    let documents = open_documents(&task.inputs, context)?;
    let Some(part) = plan.parts.first() else {
        return Err(MpdfuError::internal("combined plan has no output part"));
    };
    let sequence = &part.pages;
    let total = u32::try_from(sequence.len()).unwrap_or(u32::MAX);
    let mut warnings: Vec<String> = Vec::new();
    let runs = page_runs(sequence);
    let Some(first_run) = runs.first() else {
        return Err(MpdfuError::internal("combined plan has no source pages"));
    };
    check_cancel(observer, tool)?;
    let (mut merged, first_summary) =
        documents[first_run.input].extract_to_document(&first_run.pages)?;
    warnings.extend(first_summary.warnings);
    let mut done = first_run.pages.len();
    observer.progress(
        u32::try_from(done).unwrap_or(u32::MAX),
        total,
        &format!("{}: preparing pages", tool.verb()),
    );
    for run in runs.iter().skip(1) {
        check_cancel(observer, tool)?;
        let summary = merged.import_pages(&documents[run.input], &run.pages)?;
        warnings.extend(summary.warnings);
        done += run.pages.len();
        observer.progress(
            u32::try_from(done).unwrap_or(u32::MAX),
            total,
            &format!("{}: importing pages", tool.verb()),
        );
    }
    let blank_count = sequence
        .iter()
        .filter(|page| matches!(page, PlannedPage::Blank))
        .count();
    if blank_count > 0 {
        check_cancel(observer, tool)?;
        let size = match &task.options {
            ToolOptions::Merge(options) => options.blank_size.unwrap_or_default(),
            _ => PageSize::default(),
        };
        let summary = merged.append_blank_pages(blank_count, &size)?;
        warnings.extend(summary.warnings);
        let order = order_with_blanks(sequence);
        let summary = merged.reorder_pages(&order)?;
        warnings.extend(summary.warnings);
        done += blank_count;
        observer.progress(
            u32::try_from(done).unwrap_or(u32::MAX),
            total,
            &format!("{}: inserting blank pages", tool.verb()),
        );
    }

    // Outlines: rebuild from the sources' own outline entries, retargeted
    // at their merged positions.
    let positions = position_map(sequence);
    let mut entries: Vec<(usize, OutlineEntry)> = Vec::new();
    let mut dropped_outlines = 0usize;
    if outlines != OutlinePolicy::Drop {
        for (index, document) in documents.iter().enumerate() {
            let info = document.inspect();
            let prefix = match outlines {
                OutlinePolicy::Prefix => format!(
                    "{}: ",
                    task.inputs
                        .get(index)
                        .and_then(|input| input.path.file_stem())
                        .map_or_else(
                            || format!("input {}", index + 1),
                            |stem| stem.to_string_lossy().into_owned()
                        )
                ),
                OutlinePolicy::Keep | OutlinePolicy::Drop => String::new(),
            };
            for entry in info.outlines {
                let Some(page) = entry.page_number else {
                    dropped_outlines += 1;
                    continue;
                };
                match positions.get(&(index, page)) {
                    Some(position) => entries.push((
                        usize::try_from(*position).unwrap_or(usize::MAX),
                        OutlineEntry {
                            title: format!("{prefix}{}", entry.title),
                            page_number: Some(*position),
                            level: entry.level,
                        },
                    )),
                    None => dropped_outlines += 1,
                }
            }
        }
    }
    entries.sort_by_key(|(position, _)| *position);
    let outline_entries: Vec<OutlineEntry> = entries.into_iter().map(|(_, entry)| entry).collect();
    check_cancel(observer, tool)?;
    let summary = merged.replace_outlines(&outline_entries)?;
    warnings.extend(summary.warnings);
    if dropped_outlines > 0 && outlines != OutlinePolicy::Drop {
        warnings.push(format!(
            "{dropped_outlines} source outline entry(ies) targeted pages that were not included and were dropped"
        ));
    }

    // Forms: fail before writing, otherwise rename or drop as requested.
    let form_report = match forms {
        FormCollisionPolicy::Fail => {
            let collisions = merged.form_field_collisions();
            if !collisions.is_empty() {
                let names: Vec<String> = collisions
                    .iter()
                    .map(|collision| format!("{} ({}x)", collision.name, collision.occurrences))
                    .collect();
                return Err(MpdfuError::unsupported(format!(
                    "form field name collision(s) after combining: {}; rename or drop the forms, or choose a different set of inputs",
                    names.join(", ")
                )));
            }
            None
        }
        FormCollisionPolicy::Rename => Some(
            merged.resolve_form_field_collisions(mpdfu_engine::FormFieldCollisionPolicy::Rename)?,
        ),
        FormCollisionPolicy::Drop => Some(
            merged.resolve_form_field_collisions(mpdfu_engine::FormFieldCollisionPolicy::Drop)?,
        ),
    };
    if let Some(report) = &form_report {
        if !report.renamed.is_empty() {
            warnings.push(format!(
                "{} duplicate form field name(s) were renamed uniquely",
                report.renamed.len()
            ));
        }
        if report.dropped_fields > 0 {
            warnings.push(format!(
                "{} interactive form entr(ies) were dropped as requested",
                report.dropped_fields
            ));
        }
    }

    if context.deterministic {
        let summary = merged.normalize_timestamps(DETERMINISTIC_PDF_TIMESTAMP)?;
        warnings.extend(summary.warnings);
    }
    check_cancel(observer, tool)?;
    let save_summary = merged.save_as(&part.output, &write_options(context))?;
    warnings.extend(save_summary.warnings);
    observer.progress(total, total, &format!("{}: done", tool.verb()));

    let pages_after = merged.page_count();
    let form_data = form_report
        .as_ref()
        .map_or(serde_json::Value::Null, |report| {
            serde_json::json!({
                "collisions": report.collisions.iter().map(|collision| serde_json::json!({
                    "name": collision.name,
                    "occurrences": collision.occurrences,
                })).collect::<Vec<_>>(),
                "renamed": report.renamed.iter().map(|rename| serde_json::json!({
                    "from": rename.from,
                    "to": rename.to,
                })).collect::<Vec<_>>(),
                "dropped_fields": report.dropped_fields,
            })
        });
    let extra = serde_json::json!({
        "page_count": pages_after,
        "blank_pages": blank_count,
        "outline_entries": outline_entries.len(),
        "dropped_outlines": dropped_outlines,
        "forms": form_data,
    });
    let summary = format!(
        "{tool} wrote {} ({pages_after} page(s))",
        part.output.display(),
        tool = tool.verb()
    );
    let mut detail = format!("Output: {}\n", part.output.display());
    let _ = writeln!(detail, "Pages: {pages_after}");
    if !warnings.is_empty() {
        detail.push_str("Warnings:\n");
        for warning in &warnings {
            let _ = writeln!(detail, "  - {warning}");
        }
    }
    Ok(combined_outcome(plan, &warnings, &extra, &summary, &detail))
}

fn execute_multipart(
    task: &PageTask,
    plan: &TaskPlan,
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
) -> Result<CommandOutcome> {
    let tool = task.tool();
    let password = context.password_text();
    let engine = PdfEngine::new();
    let input_path = match task.inputs.first() {
        Some(input) => input.path.clone(),
        None => return Err(MpdfuError::internal("multipart plan has no input")),
    };
    let document = engine.open(&input_path, password.as_deref())?;
    let total = u32::try_from(
        plan.parts
            .iter()
            .map(|part| part.pages.len())
            .sum::<usize>(),
    )
    .unwrap_or(u32::MAX);
    let mut journal = WriteJournal::default();
    let mut done = 0u32;
    let mut part_data: Vec<serde_json::Value> = Vec::new();
    let options = write_options(context);
    for (index, part) in plan.parts.iter().enumerate() {
        if observer.is_cancelled() {
            journal.rollback();
            return Err(MpdfuError::cancelled(tool.verb()));
        }
        let pages: Vec<u32> = part
            .pages
            .iter()
            .filter_map(PlannedPage::source)
            .map(|(_, page)| page)
            .collect();
        journal.record(&part.output);
        let summary = match document.extract_pages(&pages, &part.output, &options) {
            Ok(summary) => summary,
            Err(err) => {
                journal.rollback();
                return Err(err);
            }
        };
        let size = bytes_of(&part.output).unwrap_or(0);
        done = done.saturating_add(u32::try_from(pages.len()).unwrap_or(u32::MAX));
        observer.progress(
            done,
            total,
            &format!("{tool}: part {}", index + 1, tool = tool.verb()),
        );
        part_data.push(serde_json::json!({
            "part": index + 1,
            "output": part.output.display().to_string(),
            "pages": pages,
            "page_count": pages.len(),
            "size_bytes": size,
            "warnings": summary.warnings,
        }));
    }
    let outputs = journal.written();
    let summary = format!(
        "{tool} wrote {} part(s) from {}",
        outputs.len(),
        input_path.display(),
        tool = tool.verb()
    );
    let mut detail = String::new();
    for item in &part_data {
        let _ = writeln!(
            detail,
            "{}: {} page(s), {} bytes",
            item["output"].as_str().unwrap_or_default(),
            item["page_count"],
            item["size_bytes"]
        );
    }
    let mut outcome = CommandOutcome::new(summary)
        .inputs(vec![input_path])
        .outputs(outputs)
        .detail(detail)
        .data(serde_json::json!({
            "tool": tool.verb(),
            "mode": plan.mode,
            "target_size_bytes": plan.target_size,
            "slack": plan.slack_note,
            "parts": part_data,
        }));
    if let Some(slack) = &plan.slack_note {
        outcome = outcome.warning(slack.clone());
    }
    Ok(outcome)
}

#[allow(
    clippy::too_many_lines,
    reason = "linear per-input rotate, save, and report loop"
)]
fn execute_rotate(
    task: &PageTask,
    plan: &TaskPlan,
    options: &RotateOptions,
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
) -> Result<CommandOutcome> {
    let password = context.password_text();
    let engine = PdfEngine::new();
    let total = u32::try_from(
        plan.parts
            .iter()
            .map(|part| part.pages.len())
            .sum::<usize>(),
    )
    .unwrap_or(u32::MAX);
    let mut done = 0u32;
    let mut journal = WriteJournal::default();
    let mut documents_data: Vec<serde_json::Value> = Vec::new();
    let options_write = write_options(context);
    for part in &plan.parts {
        if observer.is_cancelled() {
            journal.rollback();
            return Err(MpdfuError::cancelled(PageTool::Rotate.verb()));
        }
        let input_index = part
            .pages
            .iter()
            .find_map(PlannedPage::source)
            .map_or(0, |(input, _)| input);
        let Some(input) = task.inputs.get(input_index) else {
            journal.rollback();
            return Err(MpdfuError::internal(
                "rotate plan input could not be matched",
            ));
        };
        let mut document = match engine.open(&input.path, password.as_deref()) {
            Ok(document) => document,
            Err(err) => {
                journal.rollback();
                return Err(err);
            }
        };
        let mut rotated: Vec<u32> = Vec::new();
        for page in part
            .pages
            .iter()
            .filter_map(PlannedPage::source)
            .map(|(_, page)| page)
        {
            if observer.is_cancelled() {
                journal.rollback();
                return Err(MpdfuError::cancelled(PageTool::Rotate.verb()));
            }
            let step = match options.mode {
                RotationMode::Absolute => document.set_page_rotation(page, options.angle),
                RotationMode::Delta => document.rotate_page(page, options.angle),
            };
            if let Err(err) = step {
                journal.rollback();
                return Err(err);
            }
            rotated.push(page);
            done = done.saturating_add(1);
            observer.progress(
                done,
                total,
                &format!("rotate: page {page} of {}", input.path.display()),
            );
        }
        journal.record(&part.output);
        let summary = match document.save_as(&part.output, &options_write) {
            Ok(summary) => summary,
            Err(err) => {
                journal.rollback();
                return Err(err);
            }
        };
        let rotations: Vec<serde_json::Value> = {
            let saved = engine.open(&part.output, None)?;
            rotated
                .iter()
                .filter_map(|page| {
                    saved.page_info(*page).ok().map(|info| {
                    serde_json::json!({"page": page, "rotation_degrees": info.rotation_degrees})
                })
                })
                .collect()
        };
        documents_data.push(serde_json::json!({
            "input": input.path.display().to_string(),
            "output": part.output.display().to_string(),
            "mode": plan.mode,
            "angle": options.angle,
            "pages_rotated": rotated,
            "rotations": rotations,
            "warnings": summary.warnings,
        }));
    }
    let outputs = journal.written();
    let summary = format!("rotate wrote {} document(s)", outputs.len());
    let mut detail = String::new();
    for document in &documents_data {
        let _ = writeln!(
            detail,
            "{} -> {} ({} page(s))",
            document["input"].as_str().unwrap_or_default(),
            document["output"].as_str().unwrap_or_default(),
            document["pages_rotated"].as_array().map_or(0, Vec::len),
        );
    }
    Ok(CommandOutcome::new(summary)
        .inputs(task.inputs.iter().map(|input| input.path.clone()).collect())
        .outputs(outputs)
        .detail(detail)
        .data(serde_json::json!({
            "tool": "rotate",
            "mode": plan.mode,
            "documents": documents_data,
        })))
}

/// Execute a task: plan, then perform the operation with progress and
/// cancellation support.
///
/// In `--dry-run` mode the plan is returned in the outcome and nothing
/// is written. Outputs go through the runtime atomic-write API; a
/// multi-part run that fails or is cancelled removes the parts it
/// created.
///
/// # Errors
/// The same categories as [`plan_task`], plus [`MpdfuError::Cancelled`]
/// (exit 8) when the observer asks to stop, and I/O errors from writes.
pub fn execute_task(
    task: &PageTask,
    context: &OperationContext,
    observer: &mut dyn ProgressObserver,
) -> Result<CommandOutcome> {
    let plan = plan_task(task, context)?;
    if context.dry_run {
        return Ok(dry_run_outcome(&plan));
    }
    match &task.options {
        ToolOptions::Merge(options) => execute_combined(
            task,
            &plan,
            context,
            observer,
            options.outlines,
            options.forms,
        ),
        ToolOptions::Mix(_) => execute_combined(
            task,
            &plan,
            context,
            observer,
            OutlinePolicy::Keep,
            FormCollisionPolicy::Rename,
        ),
        ToolOptions::Extract(_) | ToolOptions::Split(_) => {
            execute_multipart(task, &plan, context, observer)
        }
        ToolOptions::Rotate(options) => execute_rotate(task, &plan, options, context, observer),
    }
}

#[cfg(test)]
mod tests {
    use super::{PageRun, PlannedPage, order_with_blanks, page_runs, position_map, size_parts};

    fn source(input: usize, page: u32) -> PlannedPage {
        PlannedPage::Source { input, page }
    }

    #[test]
    fn runs_split_at_input_changes_and_repeats() {
        let sequence = vec![
            source(0, 1),
            source(0, 2),
            source(1, 1),
            source(1, 2),
            source(0, 3),
            source(0, 3),
        ];
        let runs = page_runs(&sequence);
        assert_eq!(
            runs,
            vec![
                PageRun {
                    input: 0,
                    pages: vec![1, 2]
                },
                PageRun {
                    input: 1,
                    pages: vec![1, 2]
                },
                PageRun {
                    input: 0,
                    pages: vec![3]
                },
                PageRun {
                    input: 0,
                    pages: vec![3]
                },
            ]
        );
    }

    #[test]
    fn position_map_keeps_the_first_occurrence() {
        let map = position_map(&[source(0, 2), PlannedPage::Blank, source(1, 1), source(0, 2)]);
        assert_eq!(map.get(&(0, 2)), Some(&1));
        assert_eq!(map.get(&(1, 1)), Some(&3));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn blank_order_keeps_source_order_and_fills_blank_slots() {
        let sequence = vec![
            PlannedPage::Blank,
            source(0, 1),
            source(0, 2),
            PlannedPage::Blank,
            source(1, 1),
        ];
        assert_eq!(order_with_blanks(&sequence), vec![4, 1, 2, 5, 3]);
    }

    #[test]
    fn size_parts_fill_until_the_target_and_keep_oversized_pages_alone() {
        // target 100: 40+50 fits, +60 does not.
        let parts = size_parts(&[40, 50, 60, 10, 90, 20], 100);
        assert_eq!(parts, vec![vec![1, 2], vec![3, 4], vec![5], vec![6]]);
        // A page larger than the target is its own part.
        let parts = size_parts(&[200, 10], 100);
        assert_eq!(parts, vec![vec![1], vec![2]]);
        // Everything fits in one part.
        let parts = size_parts(&[10, 20], 100);
        assert_eq!(parts, vec![vec![1, 2]]);
    }
}
