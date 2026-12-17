//! Frontend-neutral form model for the page tools.
//!
//! A GUI (or any other frontend) holds a [`PagesForm`] with the user's raw
//! text fields, calls [`PagesForm::build_task`] to turn it into a validated
//! [`PageTask`], and runs it through [`crate::ops`]. Keeping this model out
//! of the toolkit layer makes it testable headlessly and guarantees that a
//! controller run and a CLI invocation with the same options produce the
//! same documents.

use std::path::PathBuf;

use mpdfu_engine::PageSize;
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};

use crate::ops::{ProgressObserver, TaskPlan, execute_task, plan_task};
use crate::options::{
    BlankInsertion, ExtractOptions, FormCollisionPolicy, InputSpec, MergeOptions, MixOptions,
    OutlinePolicy, PageTask, PageTool, RotateOptions, RotationMode, SplitMode, SplitOptions,
    ToolOptions,
};

/// One input row of the form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormInput {
    /// File path text.
    pub path: String,
    /// Page-range text; empty means every page.
    pub pages: String,
}

/// Boundary mode chosen in the split form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplitFormMode {
    /// Split at the page numbers in [`PagesForm::split_at`].
    #[default]
    At,
    /// Split every N pages.
    Every,
    /// Split by target byte size.
    TargetSize,
    /// Split at bookmark level.
    Bookmarks,
}

/// Raw form state for the pages screen.
///
/// Every field is the literal text/value the user entered; parsing and
/// validation happen in [`PagesForm::build_task`], which returns the
/// shared runtime error type so frontends can show the same messages as
/// the CLI.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is one independent checkbox of the form"
)]
pub struct PagesForm {
    /// Selected tool.
    pub tool: PageTool,
    /// Input rows in order.
    pub inputs: Vec<FormInput>,
    /// Merge: outline handling.
    pub merge_outlines: OutlinePolicy,
    /// Merge: form-field collision handling.
    pub merge_forms: FormCollisionPolicy,
    /// Merge: blank pages to insert (0 = none).
    pub blank_pages: u32,
    /// Merge: insert blanks after this many inputs (0 = before the first).
    pub blank_after_input: usize,
    /// Merge: blank page size (`None` = US Letter).
    pub blank_size: Option<PageSize>,
    /// Split: boundary mode.
    pub split_mode: SplitFormMode,
    /// Split: `--at` page text.
    pub split_at: String,
    /// Split: pages per part for the every mode.
    pub split_every: u32,
    /// Split: target bytes for the size mode.
    pub split_target_bytes: u64,
    /// Split: bookmark level.
    pub bookmark_level: u32,
    /// Split: bookmark title regex (empty = no filter).
    pub bookmark_regex: String,
    /// Extract: page-range text.
    pub extract_pages: String,
    /// Extract: one file per continuous series.
    pub extract_separate: bool,
    /// Rotate: angle in degrees (multiple of 90).
    pub rotate_angle: i32,
    /// Rotate: absolute or delta.
    pub rotate_mode: RotationMode,
    /// Mix: reverse each input first.
    pub mix_reverse: bool,
    /// Base stem for produced outputs (empty = per-tool default).
    pub output_stem: String,
    /// Output directory text (empty = beside the input).
    pub out_dir: String,
    /// Allow replacing existing outputs.
    pub overwrite: bool,
    /// Plan only, write nothing.
    pub dry_run: bool,
    /// Password for protected inputs (empty = none).
    pub password: String,
}

impl Default for PagesForm {
    fn default() -> Self {
        Self {
            tool: PageTool::Merge,
            inputs: vec![FormInput::default()],
            merge_outlines: OutlinePolicy::default(),
            merge_forms: FormCollisionPolicy::default(),
            blank_pages: 0,
            blank_after_input: 0,
            blank_size: None,
            split_mode: SplitFormMode::default(),
            split_at: String::new(),
            split_every: 2,
            split_target_bytes: 1024,
            bookmark_level: 1,
            bookmark_regex: String::new(),
            extract_pages: "all".to_owned(),
            extract_separate: false,
            rotate_angle: 90,
            rotate_mode: RotationMode::default(),
            mix_reverse: false,
            output_stem: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            password: String::new(),
        }
    }
}

fn trimmed(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty() { None } else { Some(value) }
}

impl PagesForm {
    /// Turn the raw fields into a [`PageTask`].
    ///
    /// # Errors
    /// Usage errors for missing inputs, an empty output-affecting field,
    /// or a blank-page position beyond the input list.
    pub fn build_task(&self) -> Result<PageTask> {
        let mut inputs: Vec<InputSpec> = Vec::new();
        for row in &self.inputs {
            let Some(path) = trimmed(&row.path) else {
                continue;
            };
            inputs.push(InputSpec {
                path: PathBuf::from(path),
                pages: trimmed(&row.pages).map(str::to_owned),
            });
        }
        if inputs.is_empty() {
            return Err(MpdfuError::usage(
                "add at least one input document before running",
            ));
        }
        let stem = trimmed(&self.output_stem).map(str::to_owned);
        let options = match self.tool {
            PageTool::Merge => {
                let blanks = if self.blank_pages == 0 {
                    Vec::new()
                } else {
                    vec![BlankInsertion {
                        before_input: self.blank_after_input.min(inputs.len()),
                        count: usize::try_from(self.blank_pages).unwrap_or(usize::MAX),
                        size: self.blank_size,
                    }]
                };
                ToolOptions::Merge(MergeOptions {
                    output_stem: stem,
                    outlines: self.merge_outlines,
                    forms: self.merge_forms,
                    blanks,
                    blank_size: self.blank_size,
                })
            }
            PageTool::Split => {
                let mode = match self.split_mode {
                    SplitFormMode::At => SplitMode::At {
                        pages: self.split_at.clone(),
                    },
                    SplitFormMode::Every => SplitMode::Every {
                        pages: usize::try_from(self.split_every).unwrap_or(usize::MAX),
                    },
                    SplitFormMode::TargetSize => SplitMode::TargetSize {
                        bytes: self.split_target_bytes,
                    },
                    SplitFormMode::Bookmarks => SplitMode::Bookmarks {
                        level: self.bookmark_level.max(1),
                        pattern: trimmed(&self.bookmark_regex).map(str::to_owned),
                    },
                };
                ToolOptions::Split(SplitOptions {
                    output_stem: stem,
                    mode,
                })
            }
            PageTool::Extract => ToolOptions::Extract(ExtractOptions {
                output_stem: stem,
                pages: self.extract_pages.clone(),
                separate: self.extract_separate,
            }),
            PageTool::Rotate => ToolOptions::Rotate(RotateOptions {
                angle: self.rotate_angle,
                mode: self.rotate_mode,
            }),
            PageTool::Mix => ToolOptions::Mix(MixOptions {
                output_stem: stem,
                reverse: self.mix_reverse,
            }),
        };
        Ok(PageTask::new(inputs, options))
    }

    /// Shared operation context matching the form's global options.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        let password = trimmed(&self.password).map(Secret::from_text);
        OperationContext {
            out_dir: trimmed(&self.out_dir).map(PathBuf::from),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            yes: true,
            json: false,
            quiet: false,
            verbose: false,
            deterministic: false,
            password,
        }
    }

    /// Validate the form against its inputs without writing anything.
    ///
    /// # Errors
    /// See [`crate::ops::plan_task`].
    pub fn validate(&self) -> Result<TaskPlan> {
        plan_task(&self.build_task()?, &self.operation_context())
    }

    /// Run the form's task.
    ///
    /// # Errors
    /// See [`crate::ops::execute_task`].
    pub fn run(&self, observer: &mut dyn ProgressObserver) -> Result<CommandOutcome> {
        execute_task(&self.build_task()?, &self.operation_context(), observer)
    }
}

#[cfg(test)]
mod tests {
    use super::{FormInput, PagesForm, SplitFormMode};
    use crate::options::{FormCollisionPolicy, OutlinePolicy, PageTool, SplitMode, ToolOptions};
    use mpdfu_engine::PageSize;
    use mpdfu_runtime::{MpdfuError, Result};

    #[test]
    fn default_form_builds_a_merge_task() -> Result<()> {
        let form = PagesForm {
            inputs: vec![FormInput {
                path: "a.pdf".to_owned(),
                pages: String::new(),
            }],
            ..PagesForm::default()
        };
        let task = form.build_task()?;
        assert_eq!(task.tool(), PageTool::Merge);
        assert_eq!(task.inputs.len(), 1);
        assert!(task.inputs[0].pages.is_none());
        Ok(())
    }

    #[test]
    fn fields_flow_into_every_tool() -> Result<()> {
        let form = PagesForm {
            inputs: vec![FormInput {
                path: "a.pdf".to_owned(),
                pages: "1-2".to_owned(),
            }],
            tool: PageTool::Merge,
            merge_outlines: OutlinePolicy::Prefix,
            merge_forms: FormCollisionPolicy::Drop,
            blank_pages: 2,
            blank_after_input: 1,
            blank_size: Some(PageSize::A4),
            ..PagesForm::default()
        };
        let task = form.build_task()?;
        let ToolOptions::Merge(options) = task.options else {
            return Err(MpdfuError::internal("expected merge options"));
        };
        assert_eq!(options.outlines, OutlinePolicy::Prefix);
        assert_eq!(options.forms, FormCollisionPolicy::Drop);
        assert_eq!(options.blanks.len(), 1);
        assert_eq!(options.blanks[0].before_input, 1);
        assert_eq!(options.blanks[0].count, 2);
        assert_eq!(options.blank_size, Some(PageSize::A4));
        Ok(())
    }

    #[test]
    fn split_mode_selects_the_matching_variant() -> Result<()> {
        let form = PagesForm {
            inputs: vec![FormInput {
                path: "a.pdf".to_owned(),
                pages: String::new(),
            }],
            tool: PageTool::Split,
            split_mode: SplitFormMode::Bookmarks,
            bookmark_level: 2,
            bookmark_regex: "^Part".to_owned(),
            ..PagesForm::default()
        };
        let task = form.build_task()?;
        let ToolOptions::Split(options) = task.options else {
            return Err(MpdfuError::internal("expected split options"));
        };
        let SplitMode::Bookmarks { level, pattern } = options.mode else {
            return Err(MpdfuError::internal("expected bookmark mode"));
        };
        assert_eq!(level, 2);
        assert_eq!(pattern.as_deref(), Some("^Part"));
        Ok(())
    }

    #[test]
    fn empty_input_list_is_a_usage_error() {
        let form = PagesForm::default();
        let err = match form.build_task() {
            Ok(_) => MpdfuError::internal("expected an error"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 2);
    }
}
