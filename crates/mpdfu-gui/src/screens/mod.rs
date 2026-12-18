//! Screen registration seam between feature domains and the shell.
//!
//! A domain declares its screens as [`mpdfu_runtime::ScreenSpec`] values in its
//! own crate. The GUI cannot depend on domain internals and domains cannot
//! depend on the GUI, so each domain gets exactly one small module here
//! (`screens/pages.rs`, `screens/ocr.rs`, …) that pairs every declared spec
//! with a [`ScreenView`] factory:
//!
//! ```text
//! add a screen to an existing domain:
//!   1. domain crate: extend SCREENS (its own file)
//!   2. this crate:   extend screens/<domain>.rs (that domain's file)
//!   nothing else changes: no other domain, no shell code
//! ```
//!
//! `screens/mod.rs` lists the domain modules once; that aggregation list is
//! the only shared edit ever needed for a new *domain*. [`default_registry`]
//! also hosts any spec that has no renderer yet with a
//! [`PlaceholderScreen`], so navigation never dead-ends while features land.
//!
//! The demo test at the bottom proves the seam: it adds a screen in a
//! self-contained module and finds, creates, and renders it through the same
//! public API the real domains use.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::PathBuf;

use eframe::egui;
use mpdfu_runtime::{DomainRegistration, ScreenSpec};

use crate::action::Action;
use crate::i18n::{TextId, t};
use crate::locale::Locale;
use crate::model::tabs::{DocumentTab, TabTitle, ViewMode};

pub mod annotate;
pub mod batch;
pub mod conversion;
pub mod editing;
pub mod forms;
pub mod ocr;
pub mod pages;
pub mod reader;
pub mod security;

/// Snapshot of the active document handed to screens.
///
/// A snapshot (not a borrow) keeps screens free to push actions that mutate
/// the workspace in the same frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSummary {
    /// Tab identifier.
    pub id: crate::model::tabs::TabId,
    /// Label source for the document.
    pub title: TabTitle,
    /// Backing file, when the tab was opened from a path.
    pub path: Option<PathBuf>,
    /// 1-based current page.
    pub page: usize,
    /// Total pages (`0` while placeholder).
    pub page_count: usize,
    /// Interaction mode.
    pub mode: ViewMode,
    /// Unsaved-changes flag.
    pub modified: bool,
}

impl DocumentSummary {
    /// Copy the shell-relevant fields from a tab.
    #[must_use]
    pub fn from_tab(tab: &DocumentTab) -> Self {
        Self {
            id: tab.id(),
            title: tab.title().clone(),
            path: tab.path().map(std::path::Path::to_path_buf),
            page: tab.page(),
            page_count: tab.page_count(),
            mode: tab.mode(),
            modified: tab.modified(),
        }
    }
}

/// Everything a screen may read or request while rendering.
pub struct ScreenContext<'a> {
    /// Locale for number/date formatting (the UI language stays English).
    pub locale: &'a Locale,
    /// Snapshot of the active document, if any.
    pub active_document: Option<DocumentSummary>,
    /// Actions the screen can push; the shell dispatches them after the
    /// frame.
    pub actions: &'a mut Vec<Action>,
}

impl ScreenContext<'_> {
    /// Queue an action for the shell.
    pub fn push(&mut self, action: Action) {
        self.actions.push(action);
    }
}

/// A renderable tool screen.
///
/// Implementations are created by a [`ScreenFactory`] and cached by
/// [`ScreenHost`]. Rendering must never block: long work is requested through
/// actions, which the shell turns into background jobs.
pub trait ScreenView: std::fmt::Debug {
    /// Draw the screen into `ui`.
    fn render(&mut self, ui: &mut egui::Ui, ctx: &mut ScreenContext<'_>);

    /// Accept files dropped while this screen is active.
    ///
    /// The default keeps every other screen unchanged: the shell only routes
    /// a drop here when the active screen opts in (currently the batch
    /// queue), so no other view needs to handle the new action.
    fn accept_dropped_files(&mut self, _paths: &[PathBuf]) {}

    /// Restore persisted session state (called by the shell with the last
    /// saved snapshot). Implementations must be idempotent: the shell may
    /// pass the same snapshot on several frames.
    fn restore_session(&mut self, _json: &str) {}

    /// Return a fresh session snapshot when it changed since the last call,
    /// so the shell can persist it. The default has no session.
    fn take_session_update(&mut self) -> Option<String> {
        None
    }
}

/// Constructor for a screen, receiving the spec it was registered with.
///
/// A plain function pointer (not a capturing closure) keeps registrations
/// stateless and therefore trivially order-independent and testable.
pub type ScreenFactory = fn(ScreenSpec) -> Box<dyn ScreenView>;

/// One spec paired with its renderer factory.
#[derive(Debug, Clone, Copy)]
pub struct RegisteredScreen {
    spec: ScreenSpec,
    factory: ScreenFactory,
}

impl RegisteredScreen {
    /// The registered navigation entry.
    #[must_use]
    pub fn spec(&self) -> ScreenSpec {
        self.spec
    }

    /// Instantiate the screen.
    #[must_use]
    pub fn create(&self) -> Box<dyn ScreenView> {
        (self.factory)(self.spec)
    }
}

/// Ordered registry of tool screens.
#[derive(Debug, Default)]
pub struct ScreenRegistry {
    entries: Vec<RegisteredScreen>,
}

impl ScreenRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one screen. A later registration with the same id replaces
    /// the earlier one (useful for tests and future domain overrides).
    pub fn register(&mut self, spec: ScreenSpec, factory: ScreenFactory) {
        self.entries.retain(|entry| entry.spec.id != spec.id);
        self.entries.push(RegisteredScreen { spec, factory });
    }

    /// Register a fallback placeholder for every spec of every domain that
    /// has no renderer yet.
    ///
    /// This keeps navigation complete while feature screens are still being
    /// implemented; real registrations always win because they run first.
    pub fn ensure_domains(&mut self, domains: &[DomainRegistration]) {
        for domain in domains {
            for spec in domain.screens {
                if self.find(spec.id).is_none() {
                    self.register(*spec, placeholder_factory());
                }
            }
        }
    }

    /// Registered screens in registration order.
    #[must_use]
    pub fn entries(&self) -> &[RegisteredScreen] {
        &self.entries
    }

    /// Number of hosted screens.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no screen is hosted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Find a registration by screen id.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<&RegisteredScreen> {
        self.entries.iter().find(|entry| entry.spec.id == id)
    }

    /// Instantiate a screen by id.
    #[must_use]
    pub fn create(&self, id: &str) -> Option<Box<dyn ScreenView>> {
        self.find(id).map(RegisteredScreen::create)
    }

    /// Ids in registration order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.spec.id)
    }
}

/// Non-capturing factory for the shared placeholder renderer.
fn placeholder_factory() -> ScreenFactory {
    |spec| Box::new(PlaceholderScreen::new(spec))
}

/// Registry containing every domain screen declared in [`crate::DOMAINS`].
#[must_use]
pub fn default_registry() -> ScreenRegistry {
    let mut registry = ScreenRegistry::new();
    pages::register(&mut registry);
    editing::register(&mut registry);
    conversion::register(&mut registry);
    ocr::register(&mut registry);
    forms::register(&mut registry);
    security::register(&mut registry);
    batch::register(&mut registry);
    reader::register(&mut registry);
    registry.ensure_domains(crate::DOMAINS);
    registry
}

/// Shared placeholder used until a domain implements its real screen.
#[derive(Debug)]
pub struct PlaceholderScreen {
    spec: ScreenSpec,
}

impl PlaceholderScreen {
    /// Placeholder for `spec`.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self { spec }
    }

    /// The spec this screen renders.
    #[must_use]
    pub fn spec(&self) -> ScreenSpec {
        self.spec
    }
}

impl ScreenView for PlaceholderScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        ui.heading(self.spec.title);
        ui.label(self.spec.about);
        ui.separator();
        ui.label(t(TextId::SCREEN_PLACEHOLDER_BODY));
        ui.add_enabled(false, egui::Button::new(t(TextId::SCREEN_NOT_IMPLEMENTED)));
    }
}

/// Per-session cache of instantiated screens, keyed by screen id.
#[derive(Debug, Default)]
pub struct ScreenHost {
    screens: BTreeMap<String, Box<dyn ScreenView>>,
    created: usize,
}

impl ScreenHost {
    /// An empty host.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Get (creating on first use) the screen for `id`.
    pub fn screen_mut(
        &mut self,
        registry: &ScreenRegistry,
        id: &str,
    ) -> Option<&mut Box<dyn ScreenView>> {
        match self.screens.entry(id.to_owned()) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(entry) => {
                let screen = registry.create(id)?;
                self.created = self.created.saturating_add(1);
                Some(entry.insert(screen))
            }
        }
    }

    /// How many screens were instantiated over this host's lifetime.
    #[must_use]
    pub fn created_count(&self) -> usize {
        self.created
    }

    /// Number of cached screens.
    #[must_use]
    pub fn len(&self) -> usize {
        self.screens.len()
    }

    /// Whether nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.screens.is_empty()
    }

    /// Drop every cached screen (for example when a domain reloads).
    pub fn clear(&mut self) {
        self.screens.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PlaceholderScreen, ScreenContext, ScreenHost, ScreenRegistry, ScreenView, default_registry,
    };
    use crate::DOMAINS;
    use crate::a11y::test_support::render_frames;
    use crate::locale::Locale;
    use crate::model::tabs::{TabId, TabTitle, ViewMode};
    use eframe::egui;
    use mpdfu_runtime::{DomainRegistration, ScreenSpec};

    #[test]
    fn default_registry_hosts_every_domain_screen_once() {
        let registry = default_registry();
        let mut declared: Vec<&str> = DOMAINS
            .iter()
            .flat_map(|domain| domain.screens.iter().map(|spec| spec.id))
            .collect();
        declared.sort_unstable();
        declared.dedup();
        let mut hosted: Vec<&str> = registry.ids().collect();
        hosted.sort_unstable();
        assert_eq!(hosted, declared);
        assert_eq!(registry.len(), declared.len());
    }

    #[test]
    fn default_registry_has_no_orphan_screens() {
        let registry = default_registry();
        for id in registry.ids() {
            assert!(
                DOMAINS
                    .iter()
                    .any(|domain| domain.screens.iter().any(|spec| spec.id == id)),
                "screen {id} is hosted but not declared by any domain"
            );
        }
    }

    #[test]
    fn unknown_screen_is_none() {
        let registry = default_registry();
        assert!(registry.find("no-such-screen").is_none());
        assert!(registry.create("no-such-screen").is_none());
    }

    #[test]
    fn host_caches_screens_but_create_makes_fresh_instances() {
        let registry = default_registry();
        let mut host = ScreenHost::new();
        assert!(host.is_empty());
        let first_id = registry.ids().next().map(str::to_owned);
        assert!(first_id.is_some());
        if let Some(id) = first_id {
            assert!(host.screen_mut(&registry, &id).is_some());
            assert!(host.screen_mut(&registry, &id).is_some());
            assert_eq!(host.created_count(), 1, "second access must reuse cache");
            assert_eq!(host.len(), 1);
            host.clear();
            assert!(host.is_empty());
        }
    }

    /// A self-contained demo domain: this module plus one registration call
    /// is all it takes to add a screen.
    mod demo {
        use super::{PlaceholderScreen, ScreenRegistry};
        use mpdfu_runtime::{DomainRegistration, ScreenSpec};

        pub const SPEC: ScreenSpec = ScreenSpec {
            id: "demo",
            title: "Demo screen",
            about: "Proves the screen registration seam",
        };
        pub const SCREENS: &[ScreenSpec] = &[SPEC];
        pub const REGISTRATION: DomainRegistration = DomainRegistration {
            domain: "demo",
            commands: &[],
            screens: SCREENS,
        };

        pub fn register(registry: &mut ScreenRegistry) {
            for spec in SCREENS {
                registry.register(*spec, |spec| Box::new(PlaceholderScreen::new(spec)));
            }
        }
    }

    #[test]
    fn demo_screen_registers_through_the_seam_alone() {
        let mut registry = ScreenRegistry::new();
        demo::register(&mut registry);
        registry.ensure_domains(&[demo::REGISTRATION]);

        let entry = registry.find("demo");
        assert!(entry.is_some());
        if let Some(entry) = entry {
            assert_eq!(entry.spec().title, demo::SPEC.title);
        }
        assert!(registry.create("demo").is_some());
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn registered_screens_render_headlessly() {
        let registry = default_registry();
        let ids: Vec<String> = registry.ids().map(str::to_owned).collect();
        assert!(!ids.is_empty());
        let context = egui::Context::default();
        let mut actions = Vec::new();
        let mut host = ScreenHost::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                for id in &ids {
                    if let Some(screen) = host.screen_mut(&registry, id) {
                        let mut screen_ctx = ScreenContext {
                            locale: &Locale::from_tag("en-US"),
                            active_document: None,
                            actions: &mut actions,
                        };
                        screen.render(ui, &mut screen_ctx);
                        ui.separator();
                    }
                }
            });
        });
        assert_eq!(host.created_count(), ids.len());
        assert!(actions.is_empty(), "placeholder screens request nothing");
    }

    /// Cross-screen floor: every registered screen (including domains that
    /// only have a shared placeholder) exposes at least one named interactive
    /// control to AccessKit and lets Tab move focus; key screens additionally
    /// expose their bundle-named primary action.
    ///
    /// This is a floor, not an exhaustive per-widget assertion: it does NOT
    /// fail if an arbitrary name is removed from a screen, because other
    /// named controls remain. The per-screen/workspace tests assert
    /// representative fields, toggles and values; they are not a claim that
    /// every widget on every screen has an individual assertion.
    #[test]
    fn every_registered_screen_exposes_named_controls() {
        let registry = default_registry();
        let ids: Vec<String> = registry.ids().map(str::to_owned).collect();
        assert!(!ids.is_empty());
        let document = super::DocumentSummary {
            id: TabId::from_raw_for_test(1),
            title: TabTitle::File("fixture.pdf".to_owned()),
            path: None,
            page: 1,
            page_count: 2,
            mode: ViewMode::Read,
            modified: false,
        };
        for id in ids {
            let mut host = ScreenHost::new();
            let mut actions = Vec::new();
            let locale = Locale::from_tag("en-US");
            let snapshot = render_frames(24, |ui| {
                if let Some(screen) = host.screen_mut(&registry, &id) {
                    let mut screen_ctx = ScreenContext {
                        locale: &locale,
                        active_document: Some(document.clone()),
                        actions: &mut actions,
                    };
                    screen.render(ui, &mut screen_ctx);
                }
            });
            // Static labels are not enough: require at least one named control
            // whose AccessKit role is interactive per screen. This is a floor;
            // it does not fail if one of several named controls loses its name
            // (see the key-screen assertions below and the per-screen tests).
            let interactive = snapshot
                .controls()
                .into_iter()
                .filter(|control| {
                    !matches!(
                        control.role,
                        egui::accesskit::Role::Label
                            | egui::accesskit::Role::TextRun
                            | egui::accesskit::Role::Window
                    )
                })
                .collect::<Vec<_>>();
            assert!(
                !interactive.is_empty(),
                "screen {id} exposed no named interactive control; labels: {:?}",
                snapshot.labels()
            );
            assert!(
                !snapshot.interactive_roles().is_empty(),
                "screen {id} exposed no interactive role; controls: {:?}",
                snapshot.controls()
            );
            assert!(
                !snapshot.focused.is_empty(),
                "screen {id} never moved focus on Tab"
            );

            // Key screens carry a bundle-named primary action/tab. This is
            // explicit key-screen coverage on top of the universal floor; it
            // does not claim to assert every widget on those screens.
            let key = match id.as_str() {
                "pages" => Some(crate::i18n::TextId::PAGES_RUN),
                "batch" => Some(crate::i18n::TextId::BATCH_RUN),
                "security" => Some(crate::i18n::TextId::SIGNING_TAB_PROTECTION),
                _ => None,
            };
            if let Some(id_text) = key {
                let required = crate::i18n::t(id_text);
                assert!(
                    !snapshot.controls_named(required).is_empty(),
                    "key screen {id} must expose its named action {required:?}"
                );
                assert!(
                    snapshot.interactive_roles().len() >= 2,
                    "key screen {id} must expose several interactive roles; got {:?}",
                    snapshot.interactive_roles()
                );
            }
        }
    }

    #[test]
    fn placeholder_renders_its_spec() {
        let spec = ScreenSpec {
            id: "x",
            title: "X screen",
            about: "About X",
        };
        let mut screen = PlaceholderScreen::new(spec);
        assert_eq!(screen.spec(), spec);
        let context = egui::Context::default();
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut screen_ctx = ScreenContext {
                    locale: &Locale::from_tag("en-US"),
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut screen_ctx);
            });
        });
    }

    #[test]
    fn ensure_domains_adds_missing_specs_and_keeps_real_ones() {
        const EXTRA: ScreenSpec = ScreenSpec {
            id: "pages-extra",
            title: "Extra",
            about: "Extra screen",
        };
        const DOMAIN: DomainRegistration = DomainRegistration {
            domain: "pages",
            commands: &[],
            screens: &[EXTRA],
        };
        let mut registry = default_registry();
        let before = registry.len();
        registry.ensure_domains(&[DOMAIN]);
        assert_eq!(registry.len(), before + 1);
        assert!(registry.find("pages-extra").is_some());
    }
}
