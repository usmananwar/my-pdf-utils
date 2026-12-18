//! Tab strip and document placeholder view.

use eframe::egui;

use crate::action::Action;
use crate::branding;
use crate::i18n::{TextId, t, t_args};
use crate::locale::Locale;
use crate::model::tabs::{DocumentState, DocumentTab, TabSet, TabTitle, ViewMode};
use crate::theme;

/// Rendered text for a tab label.
#[must_use]
pub fn tab_title_text(title: &TabTitle) -> String {
    match title {
        TabTitle::File(name) => name.clone(),
        TabTitle::Untitled(number) => {
            t_args(TextId::TABS_UNTITLED, &[("number", &number.to_string())])
        }
    }
}

/// Mode display text.
#[must_use]
pub fn mode_text(mode: ViewMode) -> TextId {
    match mode {
        ViewMode::Read => TextId::TABS_MODE_READ,
        ViewMode::Annotate => TextId::TABS_MODE_ANNOTATE,
        ViewMode::Edit => TextId::TABS_MODE_EDIT,
        ViewMode::Form => TextId::TABS_MODE_FORM,
    }
}

/// Changes the document view asks the shell to apply to the tab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DocumentCommand {
    /// Set the current page.
    SetPage(usize),
    /// Set the zoom factor.
    SetZoom(f32),
    /// Set the interaction mode.
    SetMode(ViewMode),
}

/// Draw the tab strip.
pub fn show_tab_strip(ui: &mut egui::Ui, tabs: &TabSet, actions: &mut Vec<Action>) {
    egui::ScrollArea::horizontal()
        .id_salt("tab_strip_scroll")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for tab in tabs.tabs() {
                    show_tab(ui, tabs, tab, actions);
                    ui.add_space(theme::SPACING.s);
                }
                let add = ui.small_button("+");
                add.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, t(TextId::MENU_OPEN))
                });
                if add.on_hover_text(t(TextId::MENU_OPEN)).clicked() {
                    actions.push(Action::OpenFilePicker);
                }
            });
        });
}

fn show_tab(ui: &mut egui::Ui, tabs: &TabSet, tab: &DocumentTab, actions: &mut Vec<Action>) {
    let active = tabs.active() == Some(tab.id());
    let title = tab_title_text(tab.title());
    let mut label = title.clone();
    if tab.modified() {
        label.push_str(" •");
    }
    let response = ui.selectable_label(active, label);
    let response = if tab.modified() {
        response.on_hover_text(t(TextId::TABS_MODIFIED))
    } else {
        response
    };
    if response.clicked() {
        actions.push(Action::ActivateTab(tab.id()));
    }
    response.context_menu(|ui| {
        if ui.button(t(TextId::TABS_CLOSE)).clicked() {
            actions.push(Action::CloseTab(tab.id()));
            ui.close();
        }
        if ui.button(t(TextId::TABS_CLOSE_OTHERS)).clicked() {
            actions.push(Action::CloseOthers(tab.id()));
            ui.close();
        }
        if ui.button(t(TextId::TABS_MOVE_LEFT)).clicked() {
            actions.push(Action::MoveTabLeft(tab.id()));
            ui.close();
        }
        if ui.button(t(TextId::TABS_MOVE_RIGHT)).clicked() {
            actions.push(Action::MoveTabRight(tab.id()));
            ui.close();
        }
    });

    let close = ui.small_button("×").on_hover_text(t(TextId::TABS_CLOSE));
    close.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            t_args(TextId::A11Y_CLOSE_TAB, &[("name", &title)]),
        )
    });
    if close.clicked() {
        actions.push(Action::CloseTab(tab.id()));
    }
}

/// Draw the active document tab.
pub fn show_document(
    ui: &mut egui::Ui,
    tab: &DocumentTab,
    locale: &Locale,
    commands: &mut Vec<DocumentCommand>,
) {
    show_document_header(ui, tab);
    ui.add_space(theme::SPACING.s);
    if tab.state() == DocumentState::Failed {
        show_failed_state(ui, tab);
        return;
    }
    show_document_controls(ui, tab, locale, commands);
    ui.separator();
    show_placeholder_canvas(ui);
}

fn show_document_header(ui: &mut egui::Ui, tab: &DocumentTab) {
    ui.horizontal(|ui| {
        ui.heading(tab_title_text(tab.title()));
        if tab.modified() {
            ui.label(
                egui::RichText::new("•")
                    .color(ui.visuals().warn_fg_color)
                    .strong(),
            )
            .on_hover_text(t(TextId::TABS_MODIFIED));
        }
        if let Some(path) = tab.path() {
            ui.label(
                egui::RichText::new(path.display().to_string())
                    .weak()
                    .small(),
            );
        }
    });
}

fn show_failed_state(ui: &mut egui::Ui, tab: &DocumentTab) {
    ui.label(
        egui::RichText::new(t(TextId::DOC_FAILED_TITLE))
            .strong()
            .color(ui.visuals().error_fg_color),
    );
    if let Some(path) = tab.path() {
        ui.label(t_args(
            TextId::DOC_MISSING,
            &[("path", &path.display().to_string())],
        ));
    }
    ui.label(egui::RichText::new(t(TextId::DOC_MISSING_HINT)).weak());
}

fn show_document_controls(
    ui: &mut egui::Ui,
    tab: &DocumentTab,
    locale: &Locale,
    commands: &mut Vec<DocumentCommand>,
) {
    ui.horizontal(|ui| {
        let page = u64::try_from(tab.page()).unwrap_or(0);
        let total = u64::try_from(tab.page_count()).unwrap_or(0);
        let page_text = t_args(
            TextId::TABS_PAGE,
            &[
                ("page", &locale.format_integer(page)),
                ("total", &locale.format_integer(total)),
            ],
        );
        let has_pages = tab.page_count() > 0;
        if labeled_button(ui, "◀", t(TextId::DOC_PAGE_PREV), has_pages).clicked() {
            commands.push(DocumentCommand::SetPage(tab.page().saturating_sub(1)));
        }
        ui.label(page_text);
        if labeled_button(ui, "▶", t(TextId::DOC_PAGE_NEXT), has_pages).clicked() {
            commands.push(DocumentCommand::SetPage(tab.page().saturating_add(1)));
        }
        ui.separator();
        if labeled_button(ui, "−", t(TextId::DOC_ZOOM_OUT), true).clicked() {
            commands.push(DocumentCommand::SetZoom(tab.zoom() - 0.1));
        }
        ui.label(locale.format_percent(f64::from(tab.zoom_percent())));
        if labeled_button(ui, "+", t(TextId::DOC_ZOOM_IN), true).clicked() {
            commands.push(DocumentCommand::SetZoom(tab.zoom() + 0.1));
        }
        ui.separator();
        ui.label(t(TextId::DOC_MODE));
        let response = egui::ComboBox::from_id_salt("document_mode")
            .selected_text(t(mode_text(tab.mode())))
            .show_ui(ui, |ui| {
                for mode in ViewMode::all() {
                    if ui
                        .selectable_label(tab.mode() == mode, t(mode_text(mode)))
                        .clicked()
                    {
                        commands.push(DocumentCommand::SetMode(mode));
                    }
                }
            });
        crate::a11y::name_combo(&response.response, t(TextId::DOC_MODE));
    });
}

fn labeled_button(
    ui: &mut egui::Ui,
    glyph: &str,
    accessible_name: &str,
    enabled: bool,
) -> egui::Response {
    let response = ui.add_enabled(enabled, egui::Button::new(glyph));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, accessible_name)
    });
    response.on_hover_text(accessible_name)
}

fn show_placeholder_canvas(ui: &mut egui::Ui) {
    let available = ui.available_size();
    let page_size = egui::vec2(
        (available.x * 0.6).clamp(240.0, 640.0),
        (available.y * 0.8).clamp(200.0, 900.0),
    );
    ui.allocate_ui_with_layout(
        available,
        egui::Layout::top_down(egui::Align::Center),
        |ui| {
            egui::Frame::group(ui.style())
                .fill(ui.visuals().extreme_bg_color)
                .corner_radius(egui::CornerRadius::same(4))
                .inner_margin(egui::Margin::same(24))
                .show(ui, |ui| {
                    ui.set_min_size(page_size);
                    ui.vertical_centered(|ui| {
                        ui.add_space(page_size.y * 0.25);
                        branding::mark(ui, 64.0);
                        ui.add_space(theme::SPACING.m);
                        ui.label(egui::RichText::new(t(TextId::DOC_PLACEHOLDER_TITLE)).strong());
                        ui.label(
                            egui::RichText::new(t(TextId::DOC_PLACEHOLDER_BODY))
                                .weak()
                                .small(),
                        );
                    });
                });
        },
    );
}
