//! Reader screen: PDF, ePub, and comic viewing with navigation, search,
//! links, thumbnails, printing, and session restore.
//!
//! The screen is a thin egui layer over [`mpdfu_reader::ReaderController`]
//! (one session per workspace tab) - all reading logic, bounds, and
//! persistence live in the reader domain and are tested there. This module
//! only renders, maps clicks to controller calls, and turns link targets into
//! shell actions (open a file, hand an address to the OS browser).
//!
//! Long work stays bounded: one page texture per frame at most, thumbnails
//! in batches of two, and a bounded texture cache. Every visible string is a
//! [`TextId`] and every icon-only button carries an accessible name.

use std::collections::{BTreeMap, VecDeque};

use eframe::egui;
use mpdfu_reader::{
    LayoutMode, OpenOutcome, PageRange, Platform, PrintOrientation, PrintPaper, PrintTicket,
    ReaderController, ReaderDocument, ReaderSettings, ViewRotation, ZoomMode, prepare_pdf,
    print_command, write_print_file,
};
use mpdfu_runtime::ScreenSpec;

use crate::action::Action;
use crate::i18n::{TextId, t, t_args};
use crate::screens::{DocumentSummary, ScreenContext, ScreenRegistry, ScreenView};

/// Register every screen the reader domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_reader::SCREENS {
        registry.register(*spec, |spec| Box::new(ReaderScreen::new(spec)));
    }
}

/// How many textures the screen keeps before evicting the oldest.
const TEXTURE_CACHE_CAPACITY: usize = 32;
/// Pages requested around the current page for thumbnails.
const THUMBNAIL_WINDOW: usize = 10;
/// Largest render DPI the screen asks the engine for.
const MAX_RENDER_DPI: f64 = 600.0;
/// Smallest render DPI (keeps tiny thumbnails legible).
const MIN_RENDER_DPI: f64 = 24.0;

/// Identity of one cached texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TextureKey {
    Page {
        tab: u64,
        page: u32,
        zoom_bits: u32,
        rotation: u16,
    },
    Thumbnail {
        tab: u64,
        page: u32,
        rotation: u16,
    },
    Comic {
        tab: u64,
        page: u32,
    },
}

/// Bounded least-recently-used texture cache.
struct TextureCache {
    entries: BTreeMap<TextureKey, egui::TextureHandle>,
    order: VecDeque<TextureKey>,
}

impl TextureCache {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &TextureKey) -> Option<egui::TextureHandle> {
        let handle = self.entries.get(key).cloned()?;
        self.order.retain(|candidate| candidate != key);
        self.order.push_back(*key);
        Some(handle)
    }

    fn insert(&mut self, key: TextureKey, handle: egui::TextureHandle) {
        self.entries.insert(key, handle);
        self.order.retain(|candidate| *candidate != key);
        self.order.push_back(key);
        while self.entries.len() > TEXTURE_CACHE_CAPACITY {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// One opened reader screen.
// i18n-exempt: clippy reason, not UI copy.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent panel toggles and one-shot UI flags, not a state machine"
)]
pub struct ReaderScreen {
    spec: ScreenSpec,
    controller: ReaderController,
    textures: TextureCache,
    active_tab: Option<u64>,
    attempted: BTreeMap<u64, std::path::PathBuf>,
    password_input: String,
    show_outline: bool,
    show_thumbnails: bool,
    show_links: bool,
    show_search: bool,
    show_print: bool,
    print_pages: String,
    print_copies: u32,
    print_orientation: PrintOrientation,
    print_paper: PrintPaper,
    print_message: Option<String>,
    message: Option<String>,
    restored: bool,
    session_dirty: bool,
    pending_restore_paths: Vec<std::path::PathBuf>,
    fullscreen_active: bool,
    last_sync: Option<(u64, usize, u32)>,
}

impl std::fmt::Debug for ReaderScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReaderScreen")
            .field("spec", &self.spec)
            .field("active_tab", &self.active_tab)
            .field("textures", &self.textures.len())
            .finish_non_exhaustive()
    }
}

impl ReaderScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            controller: ReaderController::new(ReaderSettings::default()),
            textures: TextureCache::new(),
            active_tab: None,
            attempted: BTreeMap::new(),
            password_input: String::new(),
            show_outline: false,
            show_thumbnails: false,
            show_links: false,
            show_search: false,
            show_print: false,
            print_pages: String::new(),
            print_copies: 1,
            print_orientation: PrintOrientation::Auto,
            print_paper: PrintPaper::Auto,
            print_message: None,
            message: None,
            restored: false,
            session_dirty: false,
            pending_restore_paths: Vec::new(),
            fullscreen_active: false,
            last_sync: None,
        }
    }

    /// The controller behind the screen (headless tests).
    #[must_use]
    pub fn controller(&self) -> &ReaderController {
        &self.controller
    }

    /// Mutable controller access (headless tests).
    pub fn controller_mut(&mut self) -> &mut ReaderController {
        &mut self.controller
    }

    /// Open (or focus) the session for the active tab.
    fn ensure_open(&mut self, summary: &DocumentSummary) {
        let tab = summary.id.value();
        let Some(path) = summary.path.as_deref() else {
            return;
        };
        if let Some(session) = self.controller.session(tab) {
            if session.path() == path {
                return;
            }
        }
        if self
            .attempted
            .get(&tab)
            .is_some_and(|previous| previous == path)
        {
            return;
        }
        self.attempted.insert(tab, path.to_path_buf());
        match self.controller.open_for_tab(tab, path, None) {
            OpenOutcome::Opened => self.session_dirty = true,
            OpenOutcome::PasswordRequired { .. } => {}
            OpenOutcome::Failed { message } => self.message = Some(message),
        }
    }

    /// Retry the active tab with the typed password.
    fn unlock(&mut self, tab: u64, path: &std::path::Path) {
        let outcome = self
            .controller
            .open_for_tab(tab, path, Some(&self.password_input));
        if outcome == OpenOutcome::Opened {
            self.password_input.clear();
            self.session_dirty = true;
            self.message = None;
        } else if let OpenOutcome::Failed { message } = outcome {
            self.message = Some(message);
        }
    }

    /// Push restored tabs once, then remember them for the session file.
    fn apply_pending_restore(&mut self, actions: &mut Vec<Action>) {
        if self.pending_restore_paths.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.pending_restore_paths);
        actions.push(Action::OpenFiles(paths));
    }

    fn mark_dirty(&mut self) {
        self.session_dirty = true;
    }

    /// One frame of the reader toolbar.
    // i18n-exempt: clippy reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one row group per reader control keeps the toolbar readable"
    )]
    fn show_toolbar(&mut self, ui: &mut egui::Ui, tab: u64) {
        let before = self.controller.session(tab).map(|session| {
            (
                session.view().page(),
                session.view().zoom_mode(),
                session.view().rotation(),
                session.view().layout(),
            )
        });
        let mut open_print = false;
        let mut enter_fullscreen = None::<bool>;
        let mut show_outline = self.show_outline;
        let mut show_thumbnails = self.show_thumbnails;
        let mut show_links = self.show_links;
        let mut show_search = self.show_search;
        if let Some(session) = self.controller.session_mut(tab) {
            ui.horizontal_wrapped(|ui| {
                if icon_button(ui, "◀", t(TextId::READER_PAGE_PREV), true).clicked() {
                    session.previous_page();
                }
                let page = u64::try_from(session.view().page()).unwrap_or(0);
                let total = u64::try_from(session.page_count()).unwrap_or(0);
                ui.label(t_args(
                    TextId::READER_PAGE_INDICATOR,
                    &[("page", &page.to_string()), ("total", &total.to_string())],
                ));
                if icon_button(ui, "▶", t(TextId::READER_PAGE_NEXT), true).clicked() {
                    session.next_page();
                }
                ui.separator();
                for (mode, id) in [
                    (ZoomMode::FitPage, TextId::READER_ZOOM_FIT_PAGE),
                    (ZoomMode::FitWidth, TextId::READER_ZOOM_FIT_WIDTH),
                    (ZoomMode::FitHeight, TextId::READER_ZOOM_FIT_HEIGHT),
                ] {
                    if ui
                        .selectable_label(session.view().zoom_mode() == mode, t(id))
                        .clicked()
                    {
                        session.set_zoom(mode);
                    }
                }
                if icon_button(ui, "−", t(TextId::READER_ZOOM_OUT), true).clicked() {
                    let effective = session.page_size().map_or(1.0, |size| {
                        session.view().effective_zoom(size, (600.0, 800.0))
                    });
                    session.zoom_out(effective);
                }
                if icon_button(ui, "+", t(TextId::READER_ZOOM_IN), true).clicked() {
                    let effective = session.page_size().map_or(1.0, |size| {
                        session.view().effective_zoom(size, (600.0, 800.0))
                    });
                    session.zoom_in(effective);
                }
                ui.separator();
                if icon_button(ui, "⟲", t(TextId::READER_ROTATE_CCW), true).clicked() {
                    session.rotate_ccw();
                }
                if icon_button(ui, "⟳", t(TextId::READER_ROTATE_CW), true).clicked() {
                    session.rotate_cw();
                }
                ui.separator();
                let response = egui::ComboBox::from_id_salt("reader_layout")
                    .selected_text(layout_text(session.view().layout()))
                    .show_ui(ui, |ui| {
                        for layout in LayoutMode::all() {
                            if ui
                                .selectable_label(
                                    session.view().layout() == layout,
                                    layout_text(layout),
                                )
                                .clicked()
                            {
                                let was_fullscreen =
                                    session.view().layout() == LayoutMode::Fullscreen;
                                session.set_layout(layout);
                                if was_fullscreen != (layout == LayoutMode::Fullscreen) {
                                    enter_fullscreen = Some(layout == LayoutMode::Fullscreen);
                                }
                            }
                        }
                    });
                crate::a11y::name_combo(&response.response, t(TextId::A11Y_READER_LAYOUT));
                ui.separator();
                ui.toggle_value(&mut show_outline, t(TextId::READER_OUTLINE));
                ui.toggle_value(&mut show_thumbnails, t(TextId::READER_THUMBNAILS));
                ui.toggle_value(&mut show_links, t(TextId::READER_LINKS));
                ui.toggle_value(&mut show_search, t(TextId::READER_SEARCH));
                if ui.button(t(TextId::READER_PRINT)).clicked() {
                    open_print = true;
                }
            });
        }
        self.show_outline = show_outline;
        self.show_thumbnails = show_thumbnails;
        self.show_links = show_links;
        self.show_search = show_search;
        if open_print {
            self.show_print = true;
        }
        if let Some(enable) = enter_fullscreen {
            self.fullscreen_active = enable;
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(enable));
        }
        let after = self.controller.session(tab).map(|session| {
            (
                session.view().page(),
                session.view().zoom_mode(),
                session.view().rotation(),
                session.view().layout(),
            )
        });
        if before != after {
            self.mark_dirty();
        }
    }

    /// Keyboard shortcuts for the reading area (ignored while a text field
    /// has focus so typing never pages the document).
    fn handle_keys(&mut self, ui: &egui::Ui, tab: u64) {
        if ui.ctx().wants_keyboard_input() {
            return;
        }
        let mut next = false;
        let mut previous = false;
        let mut zoom_in = false;
        let mut zoom_out = false;
        let mut rotate = false;
        ui.input(|input| {
            next =
                input.key_pressed(egui::Key::ArrowRight) || input.key_pressed(egui::Key::PageDown);
            previous =
                input.key_pressed(egui::Key::ArrowLeft) || input.key_pressed(egui::Key::PageUp);
            zoom_in = input.key_pressed(egui::Key::Plus) || input.key_pressed(egui::Key::Equals);
            zoom_out = input.key_pressed(egui::Key::Minus);
            rotate = input.key_pressed(egui::Key::R);
        });
        let Some(session) = self.controller.session_mut(tab) else {
            return;
        };
        if next {
            session.next_page();
        }
        if previous {
            session.previous_page();
        }
        if rotate {
            session.rotate_cw();
        }
        let effective = session.page_size().map_or(1.0, |size| {
            session.view().effective_zoom(size, (600.0, 800.0))
        });
        if zoom_in {
            session.zoom_in(effective);
        }
        if zoom_out {
            session.zoom_out(effective);
        }
        if next || previous || zoom_in || zoom_out || rotate {
            self.mark_dirty();
        }
    }

    /// Outline panel with expand/collapse and jump.
    fn show_outline_panel(&mut self, ui: &mut egui::Ui, tab: u64) {
        let Some(session) = self.controller.session_mut(tab) else {
            return;
        };
        let visible = session.outline().visible(session.collapsed());
        if visible.is_empty() {
            ui.label(t(TextId::READER_OUTLINE_EMPTY));
            return;
        }
        let mut jump = None;
        let mut toggle = None;
        egui::ScrollArea::vertical()
            .id_salt("reader_outline_scroll")
            .max_height(180.0)
            .show(ui, |ui| {
                for (index, depth) in visible {
                    let Some(node) = session.outline().node(index) else {
                        continue;
                    };
                    ui.horizontal(|ui| {
                        ui.add_space(f32::from(u16::try_from(depth).unwrap_or(0)) * 12.0);
                        if !node.children.is_empty() {
                            let caret = if session.collapsed().contains(&index) {
                                "▸"
                            } else {
                                "▾"
                            };
                            if ui.small_button(caret).clicked() {
                                toggle = Some(index);
                            }
                        }
                        let title = node.title.clone();
                        let enabled = node.page.is_some();
                        if ui.add_enabled(enabled, egui::Button::new(title)).clicked() {
                            jump = node.page;
                        }
                    });
                }
            });
        if let Some(index) = toggle {
            session.toggle_outline(index);
        }
        if let Some(page) = jump {
            if let Ok(page) = usize::try_from(page) {
                session.go_to_page(page);
                self.mark_dirty();
            }
        }
    }

    /// Progressive thumbnail strip.
    fn show_thumbnail_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, tab: u64) {
        let page = match self.controller.session(tab) {
            Some(session) => session.view().page(),
            None => return,
        };
        let mut thumbnails: Vec<(u32, egui::TextureHandle)> = Vec::new();
        {
            let Some(session) = self.controller.session_mut(tab) else {
                return;
            };
            session.thumbnails_mut().set_visible(
                page.saturating_sub(THUMBNAIL_WINDOW),
                page + THUMBNAIL_WINDOW,
            );
            let batch = session.thumbnail_batch();
            let rotation = session.view().rotation();
            for thumb_page in batch {
                let key = TextureKey::Thumbnail {
                    tab,
                    page: thumb_page,
                    rotation: rotation.degrees(),
                };
                if let Some(handle) = self.textures.get(&key) {
                    thumbnails.push((thumb_page, handle));
                    continue;
                }
                let Some(rendered) = session.render_thumbnail(thumb_page) else {
                    continue;
                };
                let (w, h, rgba) = rotate_rgba(
                    rendered.width_px,
                    rendered.height_px,
                    &rendered.rgba8,
                    rotation,
                );
                let image =
                    egui::ColorImage::from_rgba_unmultiplied([to_usize(w), to_usize(h)], &rgba);
                let handle = ctx.load_texture(
                    format!("reader-thumb-{tab}-{thumb_page}"),
                    image,
                    egui::TextureOptions::LINEAR,
                );
                self.textures.insert(key, handle.clone());
                thumbnails.push((thumb_page, handle));
            }
        }
        let mut jump = None;
        egui::ScrollArea::horizontal()
            .id_salt("reader_thumbnails")
            .max_height(170.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (thumb_page, handle) in &thumbnails {
                        let response = ui.add(egui::ImageButton::new(
                            egui::Image::new(handle).fit_to_exact_size(egui::vec2(80.0, 104.0)),
                        ));
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                t_args(
                                    TextId::READER_THUMBNAIL_A11Y,
                                    &[("page", &thumb_page.to_string())],
                                ),
                            )
                        });
                        if response.clicked() {
                            jump = Some(*thumb_page);
                        }
                    }
                });
            });
        if let Some(page) = jump {
            if let (Some(session), Ok(page)) =
                (self.controller.session_mut(tab), usize::try_from(page))
            {
                session.go_to_page(page);
                self.mark_dirty();
            }
        }
    }

    /// Links of the current page.
    fn show_links_panel(&mut self, ui: &mut egui::Ui, tab: u64, actions: &mut Vec<Action>) {
        let Some(session) = self.controller.session_mut(tab) else {
            return;
        };
        if session.links().is_empty() {
            ui.label(t(TextId::READER_LINKS_EMPTY));
            return;
        }
        let mut follow = None;
        let links: Vec<(usize, String, bool)> = session
            .links()
            .iter()
            .enumerate()
            .map(|(index, link)| (index, link.link.display(), link.link.is_openable()))
            .collect();
        egui::ScrollArea::vertical()
            .id_salt("reader_links_scroll")
            .max_height(140.0)
            .show(ui, |ui| {
                for (index, label, openable) in links {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(openable, egui::Button::new(label)).clicked() {
                            follow = Some(index);
                        }
                    });
                }
            });
        let mut jumped = false;
        if let Some(index) = follow {
            match session.follow_link(index) {
                mpdfu_reader::LinkOutcome::External { url } => {
                    actions.push(Action::OpenExternalUrl(url));
                }
                mpdfu_reader::LinkOutcome::LocalFile { path, .. } => {
                    actions.push(Action::OpenFiles(vec![path]));
                }
                mpdfu_reader::LinkOutcome::Broken { reason } => self.message = Some(reason),
                mpdfu_reader::LinkOutcome::Page(_) => {
                    session.refresh_links();
                    jumped = true;
                }
            }
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    session.history().can_go_back(),
                    egui::Button::new(t(TextId::READER_BACK)),
                )
                .clicked()
                && session.back().is_some()
            {
                session.refresh_links();
                jumped = true;
            }
            if ui
                .add_enabled(
                    session.history().can_go_forward(),
                    egui::Button::new(t(TextId::READER_FORWARD)),
                )
                .clicked()
                && session.forward().is_some()
            {
                session.refresh_links();
                jumped = true;
            }
        });
        if jumped {
            self.mark_dirty();
        }
    }

    /// Search panel with options, count, navigation, and result list.
    fn show_search_panel(&mut self, ui: &mut egui::Ui, tab: u64) {
        let Some(session) = self.controller.session_mut(tab) else {
            return;
        };
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(session.search_query_mut())
                    .hint_text(t(TextId::READER_SEARCH_HINT))
                    .desired_width(220.0),
            );
            crate::a11y::name_text(&response, t(TextId::READER_SEARCH));
            if ui.button(t(TextId::READER_SEARCH_RUN)).clicked() {
                session.run_search();
            }
        });
        let options = session.search_options_mut();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut options.case_sensitive, t(TextId::READER_SEARCH_CASE));
            ui.checkbox(&mut options.whole_word, t(TextId::READER_SEARCH_WHOLE));
            ui.checkbox(
                &mut options.current_page_only,
                t(TextId::READER_SEARCH_CURRENT),
            );
        });
        let (count_text, truncated) = {
            let results = session.search_results();
            (results.count_text(), results.truncated())
        };
        ui.horizontal(|ui| {
            ui.label(t_args(
                TextId::READER_SEARCH_COUNT,
                &[("count", &count_text)],
            ));
            if truncated {
                ui.label(t(TextId::READER_SEARCH_TRUNCATED));
            }
            if ui.button(t(TextId::READER_SEARCH_PREV)).clicked() {
                session.search_previous();
            }
            if ui.button(t(TextId::READER_SEARCH_NEXT)).clicked() {
                session.search_next();
            }
        });
        let (items, current, is_empty) = {
            let results = session.search_results();
            (
                results
                    .matches()
                    .iter()
                    .enumerate()
                    .take(50)
                    .map(|(index, item)| (index, item.page, item.snippet.clone()))
                    .collect::<Vec<_>>(),
                results.current_index(),
                results.is_empty(),
            )
        };
        if is_empty {
            ui.label(t(TextId::READER_SEARCH_EMPTY));
            return;
        }
        let mut jump = None;
        egui::ScrollArea::vertical()
            .id_salt("reader_search_scroll")
            .max_height(140.0)
            .show(ui, |ui| {
                for (index, page, snippet) in items {
                    let selected = current == Some(index);
                    if ui
                        .selectable_label(selected, format!("{page}: {snippet}"))
                        .clicked()
                    {
                        jump = Some(page);
                    }
                }
            });
        if let Some(page) = jump {
            if let Ok(page) = usize::try_from(page) {
                session.go_to_page(page);
                self.mark_dirty();
            }
        }
    }

    /// The print options dialog.
    fn show_print_dialog(&mut self, ctx: &egui::Context, tab: u64) {
        let mut open = self.show_print;
        let mut run = false;
        let mut cancel = false;
        egui::Window::new(t(TextId::READER_PRINT_TITLE))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t(TextId::READER_PRINT_PAGES));
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.print_pages)
                            .hint_text(t(TextId::READER_PRINT_PAGES_HINT))
                            .desired_width(140.0),
                    );
                    crate::a11y::name_text(&response, t(TextId::READER_PRINT_PAGES));
                });
                ui.horizontal(|ui| {
                    ui.label(t(TextId::READER_PRINT_COPIES));
                    let response =
                        ui.add(egui::DragValue::new(&mut self.print_copies).range(1..=999));
                    crate::a11y::name_spin(&response, t(TextId::READER_PRINT_COPIES));
                });
                ui.horizontal(|ui| {
                    ui.label(t(TextId::READER_PRINT_ORIENTATION));
                    for orientation in PrintOrientation::all() {
                        ui.selectable_value(
                            &mut self.print_orientation,
                            orientation,
                            orientation_text(orientation),
                        );
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(t(TextId::READER_PRINT_PAPER));
                    let response = egui::ComboBox::from_id_salt("reader_print_paper")
                        .selected_text(paper_text(self.print_paper))
                        .show_ui(ui, |ui| {
                            for paper in PrintPaper::all() {
                                ui.selectable_value(
                                    &mut self.print_paper,
                                    paper,
                                    paper_text(paper),
                                );
                            }
                        });
                    crate::a11y::name_combo(&response.response, t(TextId::READER_PRINT_PAPER));
                });
                if let Some(message) = &self.print_message {
                    ui.label(egui::RichText::new(message).weak());
                }
                ui.horizontal(|ui| {
                    if ui.button(t(TextId::READER_PRINT_RUN)).clicked() {
                        run = true;
                    }
                    if ui.button(t(TextId::COMMON_CANCEL)).clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel {
            open = false;
        }
        self.show_print = open;
        if run {
            self.execute_print(tab);
        }
    }

    /// Build the ticket from the dialog fields.
    fn ticket(&self) -> mpdfu_runtime::Result<PrintTicket> {
        let pages = PageRange::parse(&self.print_pages)?;
        let ticket = PrintTicket::default()
            .with_pages(pages)
            .with_copies(self.print_copies)
            .with_orientation(self.print_orientation)
            .with_paper(self.print_paper);
        ticket.validate()?;
        Ok(ticket)
    }

    /// Prepare and hand the job to the OS print path.
    fn execute_print(&mut self, tab: u64) {
        let ticket = match self.ticket() {
            Ok(ticket) => ticket,
            Err(error) => {
                self.print_message = Some(error.to_string());
                return;
            }
        };
        let temp_dir = mpdfu_runtime::config::temp_dir();
        let result = self.build_print_job(tab, &ticket, &temp_dir);
        match result {
            Ok(path) => {
                let command = print_command(Platform::current(), &path, &ticket);
                match command.spawn() {
                    Ok(_) => {
                        self.print_message = Some(t(TextId::READER_PRINT_HANDED_OFF).to_owned());
                    }
                    Err(error) => {
                        self.print_message = Some(error.to_string());
                    }
                }
            }
            Err(error) => {
                self.print_message = Some(error.to_string());
            }
        }
    }

    /// Build the print-ready PDF for the active tab.
    fn build_print_job(
        &mut self,
        tab: u64,
        ticket: &PrintTicket,
        temp_dir: &std::path::Path,
    ) -> mpdfu_runtime::Result<std::path::PathBuf> {
        let unique = format!("reader-print-{}-{tab}", std::process::id());
        let with_epub = {
            // i18n-exempt: internal error detail, not UI copy.
            let session = self.controller.session_mut(tab).ok_or_else(|| {
                mpdfu_runtime::MpdfuError::usage("no reader session is open for this tab")
            })?;
            // i18n-exempt: internal error detail, not UI copy.
            let document = session.document_mut().ok_or_else(|| {
                mpdfu_runtime::MpdfuError::usage("no document is open in this tab")
            })?;
            match document {
                ReaderDocument::Pdf(_) => false,
                ReaderDocument::Epub(_) => true,
                ReaderDocument::Comic(_) => {
                    // i18n-exempt: internal error detail, not UI copy.
                    return Err(mpdfu_runtime::MpdfuError::unsupported(
                        "printing comics is not supported; see docs/reader.md",
                    ));
                }
            }
        };
        if with_epub {
            return self.build_epub_print_job(tab, ticket, temp_dir, &unique);
        }
        // i18n-exempt: internal error detail, not UI copy.
        let session = self.controller.session_mut(tab).ok_or_else(|| {
            mpdfu_runtime::MpdfuError::usage("no reader session is open for this tab")
        })?;
        // i18n-exempt: internal error detail, not UI copy.
        let engine = session
            .document_mut()
            .and_then(ReaderDocument::engine_document_mut)
            .ok_or_else(|| mpdfu_runtime::MpdfuError::usage("no PDF is open in this tab"))?;
        let prepared = prepare_pdf(engine, ticket)?;
        let path = temp_dir.join(format!("{unique}.pdf"));
        write_print_file(&path, &prepared)?;
        Ok(path)
    }

    /// Render the selected ePub chapters to a PDF through the conversion
    /// printer, then prepare it like a PDF job.
    fn build_epub_print_job(
        &mut self,
        tab: u64,
        ticket: &PrintTicket,
        temp_dir: &std::path::Path,
        unique: &str,
    ) -> mpdfu_runtime::Result<std::path::PathBuf> {
        let (text, title) = {
            // i18n-exempt: internal error detail, not UI copy.
            let session = self.controller.session_mut(tab).ok_or_else(|| {
                mpdfu_runtime::MpdfuError::usage("no reader session is open for this tab")
            })?;
            // i18n-exempt: internal error detail, not UI copy.
            let document = session.document().ok_or_else(|| {
                mpdfu_runtime::MpdfuError::usage("no document is open in this tab")
            })?;
            let page_count = u32::try_from(document.page_count()).unwrap_or(u32::MAX);
            let plan = ticket.plan(page_count)?;
            let mut text = String::new();
            for page in &plan.pages {
                let index = usize::try_from(page.saturating_sub(1)).unwrap_or(0);
                if let Some(title) = document.chapter_title(index) {
                    text.push_str(title);
                    text.push('\n');
                }
                if let Some(chapter) = document.chapter_text(index) {
                    text.push_str(chapter);
                    text.push_str("\n\n");
                }
            }
            (text, document.title())
        };
        let out_dir = temp_dir.join(format!("{unique}-epub"));
        let options = mpdfu_conversion::PrintJobOptions {
            title: Some(title),
            format_hint: Some(mpdfu_conversion::JobFormat::Text),
            ..mpdfu_conversion::PrintJobOptions::default()
        };
        let outcome = mpdfu_conversion::process_job_bytes(text.as_bytes(), &options, &out_dir)?;
        // i18n-exempt: internal error detail, not UI copy.
        let generated = outcome
            .outputs
            .first()
            .ok_or_else(|| mpdfu_runtime::MpdfuError::internal("no print PDF was generated"))?;
        let mut engine = mpdfu_engine::Document::open(generated, None)?;
        let generated_ticket = PrintTicket::default()
            .with_copies(ticket.copies())
            .with_orientation(ticket.orientation())
            .with_paper(ticket.paper());
        let prepared = prepare_pdf(&mut engine, &generated_ticket)?;
        let path = temp_dir.join(format!("{unique}-prepared.pdf"));
        write_print_file(&path, &prepared)?;
        Ok(path)
    }

    /// Draw the page (PDF), chapter text (ePub), or comic image.
    fn show_content(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        tab: u64,
        actions: &mut Vec<Action>,
    ) {
        let kind = self
            .controller
            .session(tab)
            .and_then(|session| session.document().map(ReaderDocument::format));
        match kind {
            Some(mpdfu_reader::ReaderFormat::Pdf) => {
                let continuous = self
                    .controller
                    .session(tab)
                    .is_some_and(|session| session.view().layout() == LayoutMode::Continuous);
                let outcome = if continuous {
                    show_pdf_continuous(
                        ui,
                        ctx,
                        &mut self.controller,
                        &mut self.textures,
                        tab,
                        actions,
                    )
                } else {
                    show_pdf_page(
                        ui,
                        ctx,
                        &mut self.controller,
                        &mut self.textures,
                        tab,
                        actions,
                    )
                };
                if let Some(message) = outcome {
                    self.message = Some(message);
                }
            }
            Some(mpdfu_reader::ReaderFormat::Epub) => {
                show_epub_chapter(ui, &mut self.controller, tab);
            }
            Some(mpdfu_reader::ReaderFormat::ComicZip | mpdfu_reader::ReaderFormat::ComicRar) => {
                if let Some(message) =
                    show_comic_page(ui, ctx, &mut self.controller, &mut self.textures, tab)
                {
                    self.message = Some(message);
                }
            }
            _ => {
                ui.label(t(TextId::READER_NO_DOCUMENT));
            }
        }
    }
}

/// One icon-only button with an accessible name and tooltip.
fn icon_button(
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

fn layout_text(layout: LayoutMode) -> &'static str {
    match layout {
        LayoutMode::Single => t(TextId::READER_LAYOUT_SINGLE),
        LayoutMode::Continuous => t(TextId::READER_LAYOUT_CONTINUOUS),
        LayoutMode::Fullscreen => t(TextId::READER_LAYOUT_FULLSCREEN),
    }
}

fn orientation_text(orientation: PrintOrientation) -> &'static str {
    match orientation {
        PrintOrientation::Auto => t(TextId::READER_PRINT_ORIENTATION_AUTO),
        PrintOrientation::Portrait => t(TextId::READER_PRINT_ORIENTATION_PORTRAIT),
        PrintOrientation::Landscape => t(TextId::READER_PRINT_ORIENTATION_LANDSCAPE),
    }
}

fn paper_text(paper: PrintPaper) -> &'static str {
    match paper {
        PrintPaper::Auto => t(TextId::READER_PRINT_PAPER_AUTO),
        PrintPaper::Letter => t(TextId::READER_PRINT_PAPER_LETTER),
        PrintPaper::Legal => t(TextId::READER_PRINT_PAPER_LEGAL),
        PrintPaper::A4 => t(TextId::READER_PRINT_PAPER_A4),
        PrintPaper::A3 => t(TextId::READER_PRINT_PAPER_A3),
        PrintPaper::Tabloid => t(TextId::READER_PRINT_PAPER_TABLOID),
        PrintPaper::Executive => t(TextId::READER_PRINT_PAPER_EXECUTIVE),
    }
}

fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(0)
}

/// Rotate an RGBA8 buffer clockwise for the view rotation.
fn rotate_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    rotation: ViewRotation,
) -> (u32, u32, Vec<u8>) {
    let w = to_usize(width);
    let h = to_usize(height);
    if rotation == ViewRotation::None || w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return (width, height, rgba.to_vec());
    }
    let (new_w, new_h) = match rotation {
        ViewRotation::Cw90 | ViewRotation::Cw270 => (h, w),
        _ => (w, h),
    };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let source = (y * w + x) * 4;
            let (dest_x, dest_y) = match rotation {
                ViewRotation::Cw90 => (h - 1 - y, x),
                ViewRotation::Cw180 => (w - 1 - x, h - 1 - y),
                ViewRotation::Cw270 => (y, w - 1 - x),
                ViewRotation::None => (x, y),
            };
            let dest = (dest_y * new_w + dest_x) * 4;
            if source + 4 <= rgba.len() && dest + 4 <= out.len() {
                out[dest..dest + 4].copy_from_slice(&rgba[source..source + 4]);
            }
        }
    }
    (
        u32::try_from(new_w).unwrap_or(0),
        u32::try_from(new_h).unwrap_or(0),
        out,
    )
}

/// Map a page-space rectangle to screen space for a page displayed at
/// `zoom` with the given page size and view rotation.
fn page_rect_to_screen(
    rect: mpdfu_engine::PageBox,
    zoom: f32,
    page_size: (f32, f32),
    rotation: ViewRotation,
) -> egui::Rect {
    let (page_width, page_height) = page_size;
    let z = f64::from(zoom);
    // Unrotated screen coordinates (origin top-left).
    let left = rect.x1 * z;
    let right = rect.x2 * z;
    let top = f64::from(page_height) - rect.y2 * z;
    let bottom = f64::from(page_height) - rect.y1 * z;
    let (width, height) = (f64::from(page_width), f64::from(page_height));
    let (x1, y1, x2, y2) = match rotation {
        ViewRotation::None => (left, top, right, bottom),
        // Clockwise quarter turn: (x, y) -> (height - y, x).
        ViewRotation::Cw90 => (height - bottom, left, height - top, right),
        ViewRotation::Cw180 => (width - right, height - bottom, width - left, height - top),
        // Counter-clockwise quarter turn: (x, y) -> (y, width - x).
        ViewRotation::Cw270 => (top, width - right, bottom, width - left),
    };
    // i18n-exempt: clippy reason, not UI copy.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "page coordinates are bounded by the engine render caps"
    )]
    egui::Rect::from_min_max(
        egui::pos2(x1 as f32, y1 as f32),
        egui::pos2(x2 as f32, y2 as f32),
    )
}

/// Continuous layout: a scrollable window of pages around the current
/// one, rendering at most one new page per frame.
fn show_pdf_continuous(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    controller: &mut ReaderController,
    textures: &mut TextureCache,
    tab: u64,
    actions: &mut Vec<Action>,
) -> Option<String> {
    let (current, count) = {
        let session = controller.session(tab)?;
        (session.view().page(), session.page_count())
    };
    let mut budget = 1usize;
    let mut message = None;
    egui::ScrollArea::vertical()
        .id_salt("reader_continuous_scroll")
        .show(ui, |ui| {
            for offset in 0..3 {
                let page = current.saturating_add(offset);
                if page > count {
                    break;
                }
                if let Some(notice) = show_pdf_page_at(
                    ui,
                    ctx,
                    controller,
                    textures,
                    tab,
                    page,
                    offset == 0,
                    &mut budget,
                    actions,
                ) {
                    message = Some(notice);
                }
                ui.separator();
            }
        });
    message
}

/// Draw the current PDF page, its highlights and link hit areas.
fn show_pdf_page(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    controller: &mut ReaderController,
    textures: &mut TextureCache,
    tab: u64,
    actions: &mut Vec<Action>,
) -> Option<String> {
    let page = controller.session(tab)?.view().page();
    show_pdf_page_at(
        ui, ctx, controller, textures, tab, page, true, &mut 1, actions,
    )
}

/// Draw one PDF page. `overlays` controls search highlights and link hit
/// areas; `render_budget` limits new rasterisations so continuous layout can
/// show several pages while rendering at most one new one per frame.
#[allow(
    clippy::too_many_lines,
    clippy::single_match_else,
    clippy::too_many_arguments,
    reason = "bounded-page-pass"
)]
fn show_pdf_page_at(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    controller: &mut ReaderController,
    textures: &mut TextureCache,
    tab: u64,
    page: usize,
    overlays: bool,
    render_budget: &mut usize,
    actions: &mut Vec<Action>,
) -> Option<String> {
    let viewport = ui.available_size();
    let (page_size, zoom, rotation) = {
        let session = controller.session(tab)?;
        let page_size = session.page_size()?;
        let zoom = session
            .view()
            .effective_zoom(page_size, (f64::from(viewport.x), f64::from(viewport.y)));
        (page_size, zoom, session.view().rotation())
    };
    let (display_w, display_h) = if rotation.swaps_dimensions() {
        (page_size.1 * f64::from(zoom), page_size.0 * f64::from(zoom))
    } else {
        (page_size.0 * f64::from(zoom), page_size.1 * f64::from(zoom))
    };
    // i18n-exempt: clippy reason, not UI copy.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "display sizes are bounded by the engine render caps"
    )]
    let display = egui::vec2(display_w as f32, display_h as f32);
    let pixels_per_point = ctx.pixels_per_point();
    let dpi = (72.0 * f64::from(zoom) * f64::from(pixels_per_point))
        .clamp(MIN_RENDER_DPI, MAX_RENDER_DPI);
    let key = TextureKey::Page {
        tab,
        page: u32::try_from(page).unwrap_or(u32::MAX),
        zoom_bits: zoom.to_bits(),
        rotation: rotation.degrees(),
    };
    let mut budget_exhausted = false;
    let handle = match textures.get(&key) {
        Some(handle) => Some(handle),
        None if *render_budget == 0 => {
            budget_exhausted = true;
            None
        }
        None => {
            *render_budget = render_budget.saturating_sub(1);
            let rendered = controller
                .session(tab)
                .and_then(|session| session.document())
                .and_then(|document| document.render_page(page, dpi).ok());
            rendered.map(|rendered| {
                let (w, h, rgba) = rotate_rgba(
                    rendered.width_px,
                    rendered.height_px,
                    &rendered.rgba8,
                    rotation,
                );
                let image =
                    egui::ColorImage::from_rgba_unmultiplied([to_usize(w), to_usize(h)], &rgba);
                let handle = ctx.load_texture(
                    format!("reader-page-{tab}-{page}"),
                    image,
                    egui::TextureOptions::LINEAR,
                );
                textures.insert(key, handle.clone());
                handle
            })
        }
    };
    let (rect, _) = ui.allocate_exact_size(display, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    if let Some(handle) = handle {
        painter.image(
            handle.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        if !budget_exhausted {
            ui.label(t(TextId::READER_RENDER_FAILED));
        }
        return None;
    }
    if !overlays {
        return None;
    }
    let session = controller.session(tab)?;
    // i18n-exempt: clippy reason, not UI copy.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "page dimensions are bounded by the engine's render caps"
    )]
    let (page_width, page_height) = (page_size.0 as f32, page_size.1 as f32);
    for item in session
        .search_results()
        .on_page(u32::try_from(page).unwrap_or(u32::MAX))
    {
        if let Some(highlight) = item.rect {
            let mapped = page_rect_to_screen(highlight, zoom, (page_width, page_height), rotation);
            let screen = egui::Rect::from_min_max(
                rect.min + mapped.min.to_vec2(),
                rect.min + mapped.max.to_vec2(),
            );
            painter.rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(255, 220, 0, 90),
            );
        }
    }
    let links: Vec<(usize, Option<mpdfu_engine::PageBox>, String)> = session
        .links()
        .iter()
        .enumerate()
        .map(|(index, link)| (index, link.rect, link.link.display()))
        .collect();
    let mut clicked = None;
    for (index, link_rect, title) in links {
        let Some(link_rect) = link_rect else {
            continue;
        };
        let mapped = page_rect_to_screen(link_rect, zoom, (page_width, page_height), rotation);
        let screen = egui::Rect::from_min_max(
            rect.min + mapped.min.to_vec2(),
            rect.min + mapped.max.to_vec2(),
        );
        let response = ui.interact(
            screen,
            egui::Id::new(("reader-link", tab, page, index)),
            egui::Sense::click(),
        );
        // A raw interact region has no visible widget, so publish a complete
        // AccessKit identity: a name from the bundle, the Link role and a
        // description pointing to the keyboard-operable Links panel. egui maps
        // Enter/Space on this focused, click-sensing region to `clicked()`.
        crate::a11y::interactive(
            &response,
            &t_args(TextId::READER_LINK_OVERLAY, &[("title", &title)]),
            egui::accesskit::Role::Link,
            t(TextId::READER_LINK_OVERLAY_HINT),
        );
        if response.hovered() {
            painter.rect_stroke(
                screen,
                0.0,
                egui::Stroke::new(1.0, ui.visuals().hyperlink_color),
                egui::StrokeKind::Inside,
            );
        }
        if response.clicked() {
            clicked = Some(index);
        }
    }
    if let Some(index) = clicked {
        let session = controller.session_mut(tab)?;
        match session.follow_link(index) {
            mpdfu_reader::LinkOutcome::External { url } => {
                actions.push(Action::OpenExternalUrl(url));
            }
            mpdfu_reader::LinkOutcome::LocalFile { path, .. } => {
                actions.push(Action::OpenFiles(vec![path]));
            }
            mpdfu_reader::LinkOutcome::Broken { reason } => return Some(reason),
            mpdfu_reader::LinkOutcome::Page(_) => {}
        }
    }
    None
}

/// Draw one ePub chapter as selectable text.
fn show_epub_chapter(ui: &mut egui::Ui, controller: &mut ReaderController, tab: u64) {
    let Some(session) = controller.session_mut(tab) else {
        return;
    };
    let page = session.view().page();
    let mut jump = None;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(page > 1, egui::Button::new(t(TextId::READER_CHAPTER_PREV)))
            .clicked()
        {
            jump = Some(page.saturating_sub(1));
        }
        if ui
            .add_enabled(
                page < session.page_count(),
                egui::Button::new(t(TextId::READER_CHAPTER_NEXT)),
            )
            .clicked()
        {
            jump = Some(page.saturating_add(1));
        }
    });
    if let Some(target) = jump {
        session.go_to_page(target);
    }
    let index = session.view().page().saturating_sub(1);
    let Some(document) = session.document() else {
        return;
    };
    let title = document.chapter_title(index).unwrap_or("");
    let Some(text) = document.chapter_text(index) else {
        ui.label(t(TextId::READER_NO_DOCUMENT));
        return;
    };
    ui.heading(title);
    egui::ScrollArea::vertical()
        .id_salt("reader_epub_scroll")
        .show(ui, |ui| {
            ui.add(egui::Label::new(text).selectable(true).wrap());
        });
}

/// Draw one comic page from the archive.
// i18n-exempt: clippy reason, not UI copy.
#[allow(
    clippy::single_match_else,
    reason = "the cache miss arm decodes and uploads an image; the hit path stays a fast early return"
)]
fn show_comic_page(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    controller: &mut ReaderController,
    textures: &mut TextureCache,
    tab: u64,
) -> Option<String> {
    let page = controller.session(tab)?.view().page();
    let key = TextureKey::Comic {
        tab,
        page: u32::try_from(page).unwrap_or(u32::MAX),
    };
    let handle = match textures.get(&key) {
        Some(handle) => Some(handle),
        None => {
            let bytes = controller
                .session_mut(tab)
                .and_then(|session| session.document_mut())
                .and_then(|document| document.comic_page_bytes(page.saturating_sub(1)).ok());
            bytes.and_then(|bytes| {
                let image = image::load_from_memory(&bytes).ok()?.to_rgba8();
                let (width, height) = image.dimensions();
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [to_usize(width), to_usize(height)],
                    image.as_raw(),
                );
                let handle = ctx.load_texture(
                    format!("reader-comic-{tab}-{page}"),
                    color,
                    egui::TextureOptions::LINEAR,
                );
                textures.insert(key, handle.clone());
                Some(handle)
            })
        }
    };
    let Some(handle) = handle else {
        ui.label(t(TextId::READER_COMIC_PAGE_FAILED));
        return None;
    };
    let available = ui.available_size();
    ui.add(egui::Image::new(&handle).max_size(available));
    None
}

impl ScreenView for ReaderScreen {
    // i18n-exempt: clippy reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one screen frame: toolbar, panels, content, print, and session sync"
    )]
    fn render(&mut self, ui: &mut egui::Ui, ctx: &mut ScreenContext<'_>) {
        self.apply_pending_restore(ctx.actions);
        let active = ctx.active_document.clone();
        if let Some(summary) = &active {
            self.active_tab = Some(summary.id.value());
            self.ensure_open(summary);
        } else {
            self.active_tab = None;
        }
        ui.horizontal(|ui| {
            ui.heading(self.spec.title);
            ui.label(egui::RichText::new(self.spec.about).weak().small());
        });
        ui.separator();
        let Some(tab) = self.active_tab else {
            ui.label(t(TextId::READER_EMPTY_TITLE));
            ui.label(t(TextId::READER_EMPTY_BODY));
            if ui.button(t(TextId::READER_OPEN)).clicked() {
                ctx.push(Action::OpenFilePicker);
            }
            self.show_session_settings(ui);
            return;
        };

        if self.fullscreen_active {
            ui.horizontal(|ui| {
                if ui.button(t(TextId::READER_FULLSCREEN_EXIT)).clicked() {
                    if let Some(session) = self.controller.session_mut(tab) {
                        session.set_layout(LayoutMode::Single);
                    }
                    self.fullscreen_active = false;
                }
            });
        } else {
            self.show_toolbar(ui, tab);
        }
        self.handle_keys(ui, tab);
        if let Some(prompt) = self
            .controller
            .session(tab)
            .and_then(mpdfu_reader::ReaderSession::password_prompt)
        {
            if prompt.incorrect {
                ui.label(
                    egui::RichText::new(t(TextId::READER_PASSWORD_INCORRECT))
                        .color(ui.visuals().error_fg_color),
                );
            }
            ui.horizontal(|ui| {
                ui.label(t(TextId::READER_PASSWORD_LABEL));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.password_input)
                        .password(true)
                        .hint_text(t(TextId::READER_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::READER_PASSWORD_LABEL));
                let path = active.as_ref().and_then(|summary| summary.path.clone());
                if ui.button(t(TextId::READER_PASSWORD_UNLOCK)).clicked() {
                    if let Some(path) = path {
                        self.unlock(tab, &path);
                    }
                }
            });
        }
        if let Some(message) = &self.message {
            ui.label(egui::RichText::new(message).color(ui.visuals().error_fg_color));
        }
        let session_error: Option<String> = self
            .controller
            .session(tab)
            .filter(|session| !session.is_open())
            .and_then(|session| session.error())
            .map(str::to_owned);
        if let Some(error) = session_error {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(error).color(ui.visuals().error_fg_color));
                if ui.button(t(TextId::COMMON_RETRY)).clicked() {
                    self.attempted.remove(&tab);
                    if let Some(summary) = &active {
                        self.ensure_open(summary);
                    }
                }
            });
        }
        if self.show_outline {
            egui::CollapsingHeader::new(t(TextId::READER_OUTLINE))
                .id_salt("reader_outline_header")
                .default_open(true)
                .show(ui, |ui| self.show_outline_panel(ui, tab));
        }
        if self.show_thumbnails {
            egui::CollapsingHeader::new(t(TextId::READER_THUMBNAILS))
                .id_salt("reader_thumbnails_header")
                .default_open(true)
                .show(ui, |ui| {
                    let ctx = ui.ctx().clone();
                    self.show_thumbnail_panel(ui, &ctx, tab);
                });
        }
        if self.show_links {
            egui::CollapsingHeader::new(t(TextId::READER_LINKS))
                .id_salt("reader_links_header")
                .default_open(true)
                .show(ui, |ui| self.show_links_panel(ui, tab, ctx.actions));
        }
        if self.show_search {
            egui::CollapsingHeader::new(t(TextId::READER_SEARCH))
                .id_salt("reader_search_header")
                .default_open(true)
                .show(ui, |ui| self.show_search_panel(ui, tab));
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("reader_content_scroll")
            .show(ui, |ui| {
                let egui_ctx = ui.ctx().clone();
                self.show_content(ui, &egui_ctx, tab, ctx.actions);
            });
        if self.show_print {
            let egui_ctx = ui.ctx().clone();
            self.show_print_dialog(&egui_ctx, tab);
        }
        self.show_session_settings(ui);
        if let Some(summary) = active {
            if let Some(session) = self.controller.session(tab) {
                let page = session.view().page();
                let zoom = session.page_size().map_or(1.0, |size| {
                    session.view().effective_zoom(size, (600.0, 800.0))
                });
                let key = (tab, page, zoom.to_bits());
                if self.last_sync != Some(key) {
                    self.last_sync = Some(key);
                    // i18n-exempt: clippy reason, not UI copy.
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "zoom is clamped to a small positive range"
                    )]
                    let zoom_percent = (zoom * 100.0).round().clamp(0.0, 800.0) as u16;
                    ctx.push(Action::UpdateTabView {
                        id: summary.id,
                        page: Some(page),
                        zoom_percent: Some(zoom_percent),
                    });
                }
            }
        }
    }

    fn restore_session(&mut self, json: &str) {
        if self.restored {
            return;
        }
        self.restored = true;
        let Ok(settings) = serde_json::from_str::<ReaderSettings>(json) else {
            return;
        };
        let mut paths = settings.paths();
        if let Some(active) = settings.active {
            if active < paths.len() {
                let selected = paths.remove(active);
                paths.push(selected);
            }
        }
        let restore_enabled = settings.restore_enabled;
        self.controller = ReaderController::new(settings);
        if restore_enabled {
            self.pending_restore_paths = paths;
        }
    }

    fn take_session_update(&mut self) -> Option<String> {
        if !self.session_dirty {
            return None;
        }
        self.session_dirty = false;
        let _ = self.controller.take_snapshot(self.active_tab);
        serde_json::to_string(self.controller.settings()).ok()
    }
}

impl ReaderScreen {
    /// Restore toggle and "clear session" controls.
    fn show_session_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let mut restore = self.controller.settings().restore_enabled;
            if ui
                .checkbox(&mut restore, t(TextId::READER_RESTORE_SESSION))
                .changed()
            {
                self.controller.set_restore_enabled(restore);
                self.mark_dirty();
            }
            if ui.button(t(TextId::READER_CLEAR_SESSION)).clicked() {
                self.controller.clear_session();
                self.mark_dirty();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{ReaderScreen, TextureCache, TextureKey, rotate_rgba};
    use crate::a11y::test_support::{
        assert_description, assert_named_role, assert_reached, render_frames,
    };
    use crate::i18n::{TextId, t, t_args};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_reader::ViewRotation;

    fn screen() -> ReaderScreen {
        let registry = default_registry();
        assert!(registry.find("reader").is_some());
        ReaderScreen::new(mpdfu_reader::SCREENS[0])
    }

    fn render(screen: &mut ReaderScreen) -> Vec<crate::action::Action> {
        render_document(screen, None, vec![])
    }

    fn render_document(
        screen: &mut ReaderScreen,
        active: Option<&crate::screens::DocumentSummary>,
        events: Vec<egui::Event>,
    ) -> Vec<crate::action::Action> {
        let context = egui::Context::default();
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let input = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        };
        let _ = context.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut screen_ctx = ScreenContext {
                    locale: &locale,
                    active_document: active.cloned(),
                    actions: &mut actions,
                };
                screen.render(ui, &mut screen_ctx);
            });
        });
        actions
    }

    #[test]
    fn renders_headlessly_without_a_document() {
        let mut screen = screen();
        let actions = render(&mut screen);
        assert!(actions.is_empty());
    }

    #[test]
    fn session_restore_requests_the_remembered_tabs_once() {
        let mut screen = screen();
        let settings = mpdfu_reader::ReaderSettings {
            restore_enabled: true,
            tabs: vec![
                mpdfu_reader::ReaderTabState::new("C:/docs/a.pdf"),
                mpdfu_reader::ReaderTabState::new("C:/docs/b.epub"),
            ],
            active: Some(0),
            ..mpdfu_reader::ReaderSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap_or_default();
        screen.restore_session(&json);
        screen.restore_session(&json);
        let actions = render(&mut screen);
        assert_eq!(actions.len(), 1);
        let crate::action::Action::OpenFiles(paths) = &actions[0] else {
            return;
        };
        assert_eq!(paths.len(), 2);
        let second = render(&mut screen);
        assert!(second.is_empty(), "restore runs only once");
    }

    #[test]
    fn rotation_swaps_dimensions_and_moves_pixels() {
        let width = 2;
        let height = 1;
        let rgba = vec![
            1, 2, 3, 4, 5, 6, 7, 8, // pixel (0,0), (1,0)
        ];
        let (w, h, out) = rotate_rgba(width, height, &rgba, ViewRotation::Cw90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(out.len(), 8);
        // Clockwise: source (0,0) -> dest (0,0); source (1,0) -> dest (0,1).
        assert_eq!(&out[0..4], &[1, 2, 3, 4]);
        assert_eq!(&out[4..8], &[5, 6, 7, 8]);
        let (_, _, identity) = rotate_rgba(width, height, &rgba, ViewRotation::None);
        assert_eq!(identity, rgba);
        let (_, _, half) = rotate_rgba(width, height, &rgba, ViewRotation::Cw180);
        assert_eq!(&half[0..4], &[5, 6, 7, 8]);
        let (w270, h270, _) = rotate_rgba(width, height, &rgba, ViewRotation::Cw270);
        assert_eq!((w270, h270), (1, 2));
    }

    #[test]
    fn malformed_rgba_is_returned_unchanged() {
        let (w, h, out) = rotate_rgba(2, 2, &[1, 2, 3], ViewRotation::Cw90);
        assert_eq!((w, h), (2, 2));
        assert_eq!(out, vec![1, 2, 3]);
    }

    #[test]
    fn highlight_mapping_follows_view_rotation() {
        let rect = mpdfu_engine::PageBox {
            x1: 10.0,
            y1: 20.0,
            x2: 30.0,
            y2: 40.0,
        };
        let page = (100.0_f32, 200.0_f32);
        let none = super::page_rect_to_screen(rect, 1.0, page, ViewRotation::None);
        assert!((none.min.x - 10.0).abs() < 1e-3 && (none.min.y - 160.0).abs() < 1e-3);
        assert!((none.max.x - 30.0).abs() < 1e-3 && (none.max.y - 180.0).abs() < 1e-3);
        let cw90 = super::page_rect_to_screen(rect, 1.0, page, ViewRotation::Cw90);
        assert!((cw90.min.x - 20.0).abs() < 1e-3 && (cw90.min.y - 10.0).abs() < 1e-3);
        assert!((cw90.max.x - 40.0).abs() < 1e-3 && (cw90.max.y - 30.0).abs() < 1e-3);
        let cw180 = super::page_rect_to_screen(rect, 1.0, page, ViewRotation::Cw180);
        assert!((cw180.min.x - 70.0).abs() < 1e-3 && (cw180.min.y - 20.0).abs() < 1e-3);
        let cw270 = super::page_rect_to_screen(rect, 1.0, page, ViewRotation::Cw270);
        assert!((cw270.min.x - 160.0).abs() < 1e-3 && (cw270.min.y - 70.0).abs() < 1e-3);
        let scaled = super::page_rect_to_screen(rect, 2.0, page, ViewRotation::None);
        assert!((scaled.min.x - 20.0).abs() < 1e-3);
    }

    #[test]
    fn texture_cache_evicts_the_oldest_entry() {
        let context = egui::Context::default();
        let mut cache = TextureCache::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            for index in 0..(super::TEXTURE_CACHE_CAPACITY + 3) {
                let image = egui::ColorImage::filled([1, 1], egui::Color32::WHITE);
                let handle =
                    ctx.load_texture(format!("test-{index}"), image, egui::TextureOptions::LINEAR);
                cache.insert(
                    TextureKey::Comic {
                        tab: 1,
                        page: u32::try_from(index).unwrap_or(0),
                    },
                    handle,
                );
            }
        });
        assert_eq!(cache.len(), super::TEXTURE_CACHE_CAPACITY);
        let first = TextureKey::Comic { tab: 1, page: 0 };
        assert!(!cache.entries.contains_key(&first), "oldest evicted");
        let last = TextureKey::Comic {
            tab: 1,
            page: u32::try_from(super::TEXTURE_CACHE_CAPACITY + 2).unwrap_or(0),
        };
        assert!(cache.get(&last).is_some());
    }

    /// Minimal original PDF with `pages` pages showing selectable text.
    fn raw_pdf(pages: usize) -> Vec<u8> {
        raw_pdf_inner(pages, false)
    }

    /// Same minimal PDF, with a URI link annotation on the first page. Used to
    /// prove the rendered link hotspots are named and keyboard-operable.
    fn raw_pdf_with_link(pages: usize) -> Vec<u8> {
        raw_pdf_inner(pages, true)
    }

    fn raw_pdf_inner(pages: usize, with_link: bool) -> Vec<u8> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        let page_ids: Vec<u32> = (0..pages)
            .map(|index| 3 + u32::try_from(index).unwrap_or(0) * 3)
            .collect();
        let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        objects.push((
            2,
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.max(1)
            ),
        ));
        for (index, page_id) in page_ids.iter().enumerate() {
            let content_id = page_id + 1;
            let font_id = page_id + 2;
            let content = format!(
                "BT /F1 12 Tf 50 700 Td (generated page {}) Tj ET",
                index + 1
            );
            let annots = if with_link && index == 0 {
                // i18n-exempt: test fixture PDF object, not UI copy.
                " /Annots [<< /Type /Annot /Subtype /Link /Rect [50 700 250 720] /A << /S /URI /URI (https://example.invalid/reader-link) >> >>]"
            } else {
                ""
            };
            objects.push((
                *page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >>{annots} >>"
                ),
            ));
            objects.push((
                content_id,
                format!(
                    "<< /Length {} >>\nstream\n{content}\nendstream",
                    content.len()
                ),
            ));
            objects.push((
                font_id,
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                    .to_owned(),
            ));
        }
        let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets: Vec<(u32, usize)> = Vec::new();
        for (number, body) in &objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref_start = out.len();
        let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for number in 1..size {
            let offset = offsets
                .iter()
                .find(|(candidate, _)| *candidate == number)
                .map_or(0, |(_, offset)| *offset);
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
                .as_bytes(),
        );
        out
    }

    /// The reader toolbar exposes every icon-only control with a bundle name,
    /// and Tab traverses the navigation controls on an opened document.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts reader toolbar names, roles and focus"
    )]
    fn reader_toolbar_exposes_names_roles_and_focus() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, raw_pdf(2))?;
        let mut tabs = crate::model::tabs::TabSet::new();
        let id = tabs.open_path(&path).tab();
        let summary = crate::screens::DocumentSummary::from_tab(tabs.get(id).ok_or("tab")?);
        let mut screen = screen();
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let active = Some(&summary);
        let snapshot = render_frames(120, |ui| {
            let mut context = ScreenContext {
                locale: &locale,
                active_document: active.cloned(),
                actions: &mut actions,
            };
            screen.render(ui, &mut context);
        });

        assert_ne!(t(TextId::READER_PAGE_NEXT), TextId::READER_PAGE_NEXT.key());
        let button = egui::accesskit::Role::Button;
        for id in [
            TextId::READER_PAGE_PREV,
            TextId::READER_PAGE_NEXT,
            TextId::READER_ZOOM_OUT,
            TextId::READER_ZOOM_IN,
            TextId::READER_ROTATE_CCW,
            TextId::READER_ROTATE_CW,
            TextId::READER_PRINT,
            TextId::READER_OUTLINE,
            TextId::READER_THUMBNAILS,
            TextId::READER_LINKS,
            TextId::READER_SEARCH,
        ] {
            assert_named_role(&snapshot, t(id), button);
        }
        for id in [
            TextId::READER_ZOOM_FIT_PAGE,
            TextId::READER_ZOOM_FIT_WIDTH,
            TextId::READER_ZOOM_FIT_HEIGHT,
        ] {
            // egui exposes selectable labels as buttons.
            assert_named_role(&snapshot, t(id), button);
        }
        assert_reached(&snapshot, t(TextId::READER_PAGE_NEXT));
        assert_reached(&snapshot, t(TextId::READER_PRINT));
        assert!(
            snapshot.reached().len() >= 5,
            "Tab must cross the toolbar; focused: {:?}",
            snapshot.focused
        );
        Ok(())
    }

    /// Link hotspots drawn over a rendered page are unnamed `ui.interact`
    /// regions with no visible widget. They must expose a bundle-derived name,
    /// the `Link` role and a description pointing to the keyboard-operable
    /// Links panel, and Tab must reach a real button that follows the link.
    #[test]
    fn reader_links_are_named_and_keyboard_operable() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("links.pdf");
        std::fs::write(&path, raw_pdf_with_link(1))?;
        let mut tabs = crate::model::tabs::TabSet::new();
        let id = tabs.open_path(&path).tab();
        let summary = crate::screens::DocumentSummary::from_tab(tabs.get(id).ok_or("tab")?);
        let mut screen = screen();
        // i18n-exempt: test-only field access, not GUI copy.
        screen.show_links = true;
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let active = Some(&summary);
        let snapshot = render_frames(160, |ui| {
            let mut context = ScreenContext {
                locale: &locale,
                active_document: active.cloned(),
                actions: &mut actions,
            };
            screen.render(ui, &mut context);
        });

        // i18n-exempt: link target comes from the generated PDF, not UI copy.
        let title = "https://example.invalid/reader-link";
        let overlay = t_args(TextId::READER_LINK_OVERLAY, &[("title", title)]);
        assert_named_role(&snapshot, &overlay, egui::accesskit::Role::Link);
        assert_description(&snapshot, &overlay, t(TextId::READER_LINK_OVERLAY_HINT));
        // The panel button carries the link's visible label and is keyboard
        // reachable, so following the link never needs the mouse.
        assert_named_role(&snapshot, title, egui::accesskit::Role::Button);
        assert_reached(&snapshot, title);
        Ok(())
    }

    /// Headless reader-session memory proxy, ignored during normal CI. Opens a
    /// 2,000-page document in a real reader session, renders page 1 and a
    /// bounded thumbnail batch, then holds the session while the harness
    /// samples the test process's peak working set. Interactive display
    /// composition remains a separate manual gate.
    #[test]
    #[ignore = "benchmark: headless 2000p reader session render"]
    fn bench_headless_render_session_2000p() -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::var("MPDFU_BENCH_PDF")?;
        let mut tabs = crate::model::tabs::TabSet::new();
        let id = tabs.open_path(std::path::Path::new(&path)).tab();
        let summary = crate::screens::DocumentSummary::from_tab(tabs.get(id).ok_or("tab")?);
        let mut screen = screen();
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let active = Some(&summary);
        let _ = render_frames(4, |ui| {
            let mut context = ScreenContext {
                locale: &locale,
                active_document: active.cloned(),
                actions: &mut actions,
            };
            screen.render(ui, &mut context);
        });
        let mut rendered = 0;
        if let Some(session) = screen.controller.session_mut(id.value()) {
            if let Some(document) = session.document() {
                let _ = document.render_page(1, 150.0)?;
                rendered += 1;
            }
            for page in 1..=24 {
                if session.render_thumbnail(page).is_some() {
                    rendered += 1;
                }
            }
        }
        println!("BENCH_SESSION_RENDERED={rendered}");
        println!("BENCH_SESSION_PAGES={}", summary.page_count);
        Ok(())
    }

    #[test]
    fn renders_an_opened_pdf_from_the_active_tab() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, raw_pdf(2))?;
        let mut tabs = crate::model::tabs::TabSet::new();
        let id = tabs.open_path(&path).tab();
        let summary = crate::screens::DocumentSummary::from_tab(tabs.get(id).ok_or("tab")?);
        let mut screen = screen();
        let actions = render_document(&mut screen, Some(&summary), vec![]);
        let session = screen.controller().session(id.value()).ok_or("session")?;
        assert!(session.is_open());
        assert_eq!(session.page_count(), 2);
        assert!(!screen.textures.entries.is_empty(), "page texture cached");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, crate::action::Action::UpdateTabView { .. }))
        );
        // Continuous layout renders the same session without a reload.
        if let Some(session) = screen.controller_mut().session_mut(id.value()) {
            session.set_layout(mpdfu_reader::LayoutMode::Continuous);
        }
        let _ = render_document(&mut screen, Some(&summary), vec![]);
        let session = screen.controller().session(id.value()).ok_or("session")?;
        assert_eq!(
            session.view().layout(),
            mpdfu_reader::LayoutMode::Continuous
        );
        assert_eq!(session.page_count(), 2);
        let snapshot = screen.take_session_update().ok_or("session update")?;
        assert!(snapshot.contains("doc.pdf"));
        Ok(())
    }

    #[test]
    fn keyboard_pages_the_open_document() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, raw_pdf(2))?;
        let mut tabs = crate::model::tabs::TabSet::new();
        let id = tabs.open_path(&path).tab();
        let summary = crate::screens::DocumentSummary::from_tab(tabs.get(id).ok_or("tab")?);
        let mut screen = screen();
        let _ = render_document(&mut screen, Some(&summary), vec![]);
        let event = egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = render_document(&mut screen, Some(&summary), vec![event]);
        let session = screen.controller().session(id.value()).ok_or("session")?;
        assert_eq!(session.view().page(), 2);
        Ok(())
    }
}
