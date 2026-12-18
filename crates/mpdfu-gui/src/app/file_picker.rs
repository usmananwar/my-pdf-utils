//! In-app file picker (the documented fallback for OS-native dialogs).
//!
//! # Why not a native dialog
//!
//! A native file dialog would mean adding `rfd` (or writing platform FFI by
//! hand). On Linux `rfd` either pulls GTK3 - a new native system dependency
//! that CI does not install - or the XDG portal stack (D-Bus, async runtimes),
//! and hand-written COM/AppKit code would require `unsafe`, which this
//! workspace forbids. The shell therefore uses this product-owned picker plus
//! drag-and-drop, recent files, and the command line, all of which stay pure
//! Rust with no new system dependencies. The directory listing/sorting logic
//! is a plain model, tested with an injected temporary directory.

use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui;

use crate::i18n::{TextId, t, t_args};
use crate::locale::{DateTimeParts, Locale};
use crate::model::files::is_supported;

/// Kind of a picker row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerEntryKind {
    /// A folder; activating it navigates into it.
    Directory,
    /// A file the shell can open.
    SupportedFile,
}

/// One row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerEntry {
    /// File or folder name.
    pub name: String,
    /// Full path.
    pub path: PathBuf,
    /// Row kind.
    pub kind: PickerEntryKind,
    /// File size in bytes (files only).
    pub size: Option<u64>,
    /// Last modification time (files only).
    pub modified: Option<DateTimeParts>,
}

/// What the picker decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerOutcome {
    /// Open this file.
    Open(PathBuf),
    /// Close the picker without opening anything.
    Cancel,
}

/// A picker problem, rendered through the string bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerError {
    /// The requested path is not a directory.
    NotADirectory(PathBuf),
    /// The directory could not be read.
    Unreadable(String),
}

impl PickerError {
    /// Localized one-line message.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotADirectory(path) => t_args(
                TextId::PICKER_NOT_A_DIR,
                &[("path", &path.display().to_string())],
            ),
            Self::Unreadable(detail) => t_args(TextId::PICKER_UNREADABLE, &[("detail", detail)]),
        }
    }
}

/// Directory browser state.
#[derive(Debug)]
pub struct FilePicker {
    dir: PathBuf,
    entries: Vec<PickerEntry>,
    selected: Option<usize>,
    path_input: String,
    error: Option<PickerError>,
}

impl FilePicker {
    /// Browse `dir` (a failed read is shown inside the picker, not returned).
    #[must_use]
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let mut picker = Self {
            dir: dir.into(),
            entries: Vec::new(),
            selected: None,
            path_input: String::new(),
            error: None,
        };
        picker.refresh();
        picker
    }

    /// Current directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Rows: folders first, then supported files, each sorted
    /// case-insensitively by name.
    #[must_use]
    pub fn entries(&self) -> &[PickerEntry] {
        &self.entries
    }

    /// Highlighted row.
    #[must_use]
    pub fn selected(&self) -> Option<&PickerEntry> {
        self.selected.and_then(|index| self.entries.get(index))
    }

    /// Current problem, if any.
    #[must_use]
    pub fn error(&self) -> Option<&PickerError> {
        self.error.as_ref()
    }

    /// Re-read the current directory. Hidden (dot) entries are skipped; only
    /// folders and supported files are listed.
    pub fn refresh(&mut self) {
        self.path_input = self.dir.display().to_string();
        self.entries.clear();
        self.selected = None;
        let read = match fs::read_dir(&self.dir) {
            Ok(read) => read,
            Err(error) => {
                self.error = Some(PickerError::Unreadable(error.to_string()));
                return;
            }
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                dirs.push(PickerEntry {
                    name,
                    path,
                    kind: PickerEntryKind::Directory,
                    size: None,
                    modified: None,
                });
            } else if file_type.is_file() && is_supported(&path) {
                let metadata = entry.metadata().ok();
                files.push(PickerEntry {
                    name,
                    path,
                    kind: PickerEntryKind::SupportedFile,
                    size: metadata.as_ref().map(fs::Metadata::len),
                    modified: metadata
                        .and_then(|metadata| metadata.modified().ok())
                        .map(DateTimeParts::from_system_time_local),
                });
            }
        }
        sort_entries(&mut dirs);
        sort_entries(&mut files);
        dirs.extend(files);
        self.entries = dirs;
        self.error = None;
    }

    /// Navigate into `dir`. Returns `false` (and records the problem) when it
    /// is not a readable directory.
    pub fn navigate(&mut self, dir: impl Into<PathBuf>) -> bool {
        let dir = dir.into();
        if !dir.is_dir() {
            self.error = Some(PickerError::NotADirectory(dir));
            return false;
        }
        self.dir = dir;
        self.refresh();
        self.error.is_none()
    }

    /// Navigate to the parent folder, if there is one.
    pub fn go_up(&mut self) -> bool {
        match self.dir.parent() {
            Some(parent) => {
                let parent = parent.to_path_buf();
                self.navigate(parent)
            }
            None => false,
        }
    }

    /// Highlight a row by index.
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index.filter(|index| *index < self.entries.len());
    }

    /// Activate a row: folders navigate, files are chosen.
    pub fn activate(&mut self, index: usize) -> Option<PickerOutcome> {
        let entry = self.entries.get(index)?.clone();
        match entry.kind {
            PickerEntryKind::Directory => {
                self.navigate(entry.path);
                None
            }
            PickerEntryKind::SupportedFile => Some(PickerOutcome::Open(entry.path)),
        }
    }

    /// Interpret the path input: a folder navigates, a supported file is
    /// chosen. Anything else leaves the picker unchanged.
    pub fn activate_path_input(&mut self) -> Option<PickerOutcome> {
        let path = PathBuf::from(self.path_input.trim());
        if path.is_dir() {
            self.navigate(path);
            return None;
        }
        if path.is_file() && is_supported(&path) {
            return Some(PickerOutcome::Open(path));
        }
        if !path.as_os_str().is_empty() {
            self.error = Some(PickerError::NotADirectory(path));
        }
        None
    }
}

fn sort_entries(entries: &mut [PickerEntry]) {
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Draw the picker modal. Returns its decision, if one was made.
pub fn show_file_picker(
    ctx: &egui::Context,
    picker: &mut FilePicker,
    locale: &Locale,
) -> Option<PickerOutcome> {
    let mut outcome = None;
    egui::Modal::new(egui::Id::new("shell_file_picker")).show(ctx, |ui| {
        ui.set_min_width(560.0);
        ui.heading(t(TextId::PICKER_TITLE));
        ui.horizontal(|ui| {
            let can_go_up = picker.dir().parent().is_some();
            let up = ui.add_enabled(can_go_up, egui::Button::new("↑"));
            up.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, can_go_up, t(TextId::PICKER_UP))
            });
            if up.on_hover_text(t(TextId::PICKER_UP)).clicked() {
                picker.go_up();
            }
            ui.label(
                egui::RichText::new(t_args(
                    TextId::PICKER_LOCATION,
                    &[("path", &picker.dir().display().to_string())],
                ))
                .monospace()
                .small(),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t(TextId::PICKER_PATH));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut picker.path_input).desired_width(f32::INFINITY),
            );
            crate::a11y::name_text(&edit, t(TextId::PICKER_PATH));
            let enter = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let clicked = ui.button(t(TextId::COMMON_OPEN)).clicked();
            if enter || clicked {
                outcome = picker.activate_path_input();
            }
        });
        if let Some(error) = picker.error() {
            ui.label(egui::RichText::new(error.message()).color(ui.visuals().error_fg_color));
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(280.0)
            .show(ui, |ui| {
                if picker.entries().is_empty() {
                    ui.label(egui::RichText::new(t(TextId::PICKER_EMPTY)).weak());
                }
                let mut activate = None;
                let mut clicked_row = None;
                let entries = picker.entries().to_vec();
                let selected_entry = picker.selected().cloned();
                for (index, entry) in entries.iter().enumerate() {
                    let selected = selected_entry.as_ref() == Some(entry);
                    let label = match entry.kind {
                        PickerEntryKind::Directory => format!("{}/", entry.name),
                        PickerEntryKind::SupportedFile => entry.name.clone(),
                    };
                    let response = ui.selectable_label(selected, label);
                    if response.clicked() {
                        clicked_row = Some(index);
                    }
                    if response.double_clicked() {
                        activate = Some(index);
                    }
                    if entry.kind == PickerEntryKind::SupportedFile {
                        let mut meta = Vec::new();
                        if let Some(size) = entry.size {
                            meta.push(locale.format_file_size(size));
                        }
                        if let Some(modified) = entry.modified {
                            meta.push(locale.format_date(modified));
                        }
                        if !meta.is_empty() {
                            response.on_hover_text(meta.join(" · "));
                        }
                    }
                }
                if let Some(index) = clicked_row {
                    picker.select(Some(index));
                }
                if let Some(index) = activate {
                    outcome = picker.activate(index);
                }
            });
        ui.separator();
        ui.horizontal(|ui| {
            let chosen = picker.selected().and_then(|entry| {
                (entry.kind == PickerEntryKind::SupportedFile).then(|| entry.path.clone())
            });
            let open = ui.add_enabled(chosen.is_some(), egui::Button::new(t(TextId::PICKER_OPEN)));
            if open.clicked() {
                outcome = chosen.map(PickerOutcome::Open);
            }
            if ui.button(t(TextId::PICKER_CANCEL)).clicked() {
                outcome = Some(PickerOutcome::Cancel);
            }
        });
    });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        return Some(PickerOutcome::Cancel);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::{FilePicker, PickerEntryKind, PickerError, PickerOutcome};
    use std::fs;

    fn fixture() -> std::result::Result<tempfile::TempDir, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("sub"))?;
        fs::create_dir(dir.path().join("Another"))?;
        fs::write(dir.path().join("b.pdf"), b"%PDF-1.4")?;
        fs::write(dir.path().join("a.PDF"), b"%PDF-1.4")?;
        fs::write(dir.path().join("notes.txt"), b"text")?;
        fs::write(dir.path().join(".hidden.pdf"), b"hidden")?;
        Ok(dir)
    }

    #[test]
    fn listing_is_filtered_and_sorted() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = fixture()?;
        let picker = FilePicker::open(dir.path());
        let names: Vec<&str> = picker
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["Another", "sub", "a.PDF", "b.pdf"]);
        assert_eq!(picker.entries()[0].kind, PickerEntryKind::Directory);
        assert_eq!(picker.entries()[2].kind, PickerEntryKind::SupportedFile);
        assert!(picker.error().is_none());
        Ok(())
    }

    #[test]
    fn navigation_up_down_and_invalid() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = fixture()?;
        let mut picker = FilePicker::open(dir.path());
        assert!(picker.navigate(dir.path().join("sub")));
        assert_eq!(picker.dir(), dir.path().join("sub"));
        assert!(picker.go_up());
        assert_eq!(picker.dir(), dir.path());

        assert!(!picker.navigate(dir.path().join("does-not-exist")));
        assert_eq!(
            picker.error(),
            Some(&PickerError::NotADirectory(
                dir.path().join("does-not-exist")
            ))
        );
        assert!(
            picker
                .error()
                .is_some_and(|error| { !error.message().is_empty() })
        );
        Ok(())
    }

    #[test]
    fn activation_opens_files_and_enters_folders()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = fixture()?;
        let mut picker = FilePicker::open(dir.path());
        let folder = picker
            .entries()
            .iter()
            .position(|entry| entry.kind == PickerEntryKind::Directory);
        assert!(folder.is_some());
        if let Some(index) = folder {
            assert_eq!(picker.activate(index), None);
            assert_eq!(picker.dir(), dir.path().join("Another"));
        }
        assert!(picker.go_up());
        let file = picker
            .entries()
            .iter()
            .position(|entry| entry.kind == PickerEntryKind::SupportedFile);
        assert!(file.is_some());
        if let Some(index) = file {
            picker.select(Some(index));
            assert!(matches!(
                picker.activate(index),
                Some(PickerOutcome::Open(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn path_input_accepts_folders_and_files() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = fixture()?;
        let mut picker = FilePicker::open(dir.path());
        picker.path_input = dir.path().join("sub").display().to_string();
        assert_eq!(picker.activate_path_input(), None);
        assert_eq!(picker.dir(), dir.path().join("sub"));

        picker.path_input = dir.path().join("b.pdf").display().to_string();
        assert!(matches!(
            picker.activate_path_input(),
            Some(PickerOutcome::Open(path)) if path == dir.path().join("b.pdf")
        ));

        picker.path_input = dir.path().join("nope").display().to_string();
        assert_eq!(picker.activate_path_input(), None);
        assert!(picker.error().is_some());
        Ok(())
    }

    #[test]
    fn unreadable_directory_is_reported_without_panicking()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("gone");
        let mut picker = FilePicker::open(&missing);
        assert!(matches!(picker.error(), Some(PickerError::Unreadable(_))));
        assert!(picker.entries().is_empty());
        assert!(picker.selected().is_none());
        picker.select(Some(0));
        assert!(picker.selected().is_none());
        Ok(())
    }
}
