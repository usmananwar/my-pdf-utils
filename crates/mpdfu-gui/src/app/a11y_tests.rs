//! AccessKit conformance tests for the shell surfaces.
//!
//! These complement the per-screen tests in `crates/mpdfu-gui/src/screens`:
//! they drive the real menu bar, navigation, tab strip, status bar, command
//! palette, file picker and modal dialogs through a headless `egui::Context`
//! with AccessKit enabled, and assert programmatic names, roles, values and
//! keyboard focus. No window or OS screen reader is involved.

use std::path::Path;

use eframe::egui;

use super::{Shell, dialogs::Modal, file_picker::FilePicker};
use crate::a11y::test_support::{
    Snapshot, assert_named_role, assert_reached, assert_value, render_context_frames,
};
use crate::i18n::{TextId, t, t_args};
use crate::model::workspace::MainView;
use crate::screens;
use mpdfu_runtime::config::AppDirs;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

fn headless_shell(dir: &Path) -> Shell {
    let dirs = AppDirs::new(dir, dir, dir);
    let mut shell = Shell::new(&dirs);
    shell.settings.settings_mut().welcome_dismissed = true;
    shell.modals.clear();
    shell
}

fn snapshot(shell: &mut Shell) -> Snapshot {
    render_context_frames(16, |ctx| shell.update_ui(ctx))
}

#[test]
fn shell_menu_navigation_and_status_expose_named_controls() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut shell = headless_shell(dir.path());
    let snap = snapshot(&mut shell);
    for id in [
        TextId::MENU_FILE,
        TextId::MENU_VIEW,
        TextId::MENU_TOOLS,
        TextId::MENU_HELP,
        TextId::NAV_HOME,
        TextId::HOME_OPEN_FILE,
    ] {
        assert_named_role(&snap, t(id), egui::accesskit::Role::Button);
    }
    for spec in screens() {
        // i18n-exempt: test-only assertion diagnostics, not GUI copy.
        assert!(
            snap.labels().iter().any(|label| label == spec.title),
            "screen {:?} is missing from shell navigation: {:?}",
            spec.title,
            snap.labels()
        );
    }
    assert_reached(&snap, t(TextId::MENU_FILE));
    assert_reached(&snap, t(TextId::NAV_HOME));
    Ok(())
}

#[test]
fn command_palette_exposes_a_named_query_field_and_commands() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut shell = headless_shell(dir.path());
    shell.palette.open();
    *shell.palette.query_mut() = "page".to_owned();
    let snap = snapshot(&mut shell);
    assert_named_role(
        &snap,
        t(TextId::A11Y_PALETTE_QUERY),
        egui::accesskit::Role::TextInput,
    );
    assert_value(&snap, t(TextId::A11Y_PALETTE_QUERY), "page");
    // i18n-exempt: expected domain label in a test assertion, not GUI copy.
    assert!(
        snap.labels().iter().any(|label| label == "Page Tools"),
        "filter commands must remain accessible: {:?}",
        snap.labels()
    );
    assert_reached(&snap, t(TextId::A11Y_PALETTE_QUERY));
    Ok(())
}

#[test]
fn file_picker_exposes_named_path_field_and_buttons() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut shell = headless_shell(dir.path());
    shell.picker = Some(FilePicker::open(dir.path()));
    let snap = snapshot(&mut shell);
    assert_named_role(
        &snap,
        t(TextId::PICKER_PATH),
        egui::accesskit::Role::TextInput,
    );
    for id in [
        TextId::PICKER_UP,
        TextId::PICKER_OPEN,
        TextId::PICKER_CANCEL,
    ] {
        assert_named_role(&snap, t(id), egui::accesskit::Role::Button);
    }
    assert_reached(&snap, t(TextId::PICKER_PATH));
    Ok(())
}

#[test]
fn modal_dialogs_expose_named_buttons_and_default_focus() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut shell = headless_shell(dir.path());
    let id = shell.modals.next_id();
    shell.modals.push(Modal::quit(id, 1));
    let snap = snapshot(&mut shell);
    for id in [TextId::COMMON_DISCARD, TextId::COMMON_CANCEL] {
        assert_named_role(&snap, t(id), egui::accesskit::Role::Button);
    }
    // i18n-exempt: test-only assertion diagnostic, not GUI copy.
    assert!(
        snap.focused
            .iter()
            .any(|name| name == t(TextId::COMMON_CANCEL)),
        // i18n-exempt: test-only assertion diagnostic.
        "the safe cancel action must hold focus: {:?}",
        snap.focused
    );
    Ok(())
}

#[test]
fn shell_document_tabs_expose_named_close_controls() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut shell = headless_shell(dir.path());
    // Use the production action path so the real tab model and view are drawn.
    let document = dir.path().join("a11y.pdf");
    std::fs::write(&document, b"%PDF-1.4\n")?;
    shell.open_files(std::slice::from_ref(&document));
    assert!(matches!(shell.workspace.view(), MainView::Document(_)));
    let snap = snapshot(&mut shell);
    // i18n-exempt: test-only assertion diagnostic, not GUI copy.
    assert!(
        snap.labels()
            .iter()
            .any(|label| { label == &t_args(TextId::A11Y_CLOSE_TAB, &[("name", "a11y.pdf")]) }),
        // i18n-exempt: test-only assertion diagnostic.
        "tab close controls must be named: {:?}",
        snap.labels()
    );
    Ok(())
}
