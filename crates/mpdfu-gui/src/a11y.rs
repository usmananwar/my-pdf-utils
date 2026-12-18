//! Accessibility support shared by every GUI surface.
//!
//! Two related concerns live here:
//!
//! * [`name`] attaches a programmatic accessible name to a widget response.
//!   egui derives a text field's AccessKit name from its current value and
//!   placeholder, so an empty field would otherwise be nameless to a screen
//!   reader even when a visible label sits next to it. Calling this after the
//!   widget was added fills the node's label while preserving the role, value,
//!   and placeholder egui already published.
//! * [`test_support`] drives a screen headlessly with AccessKit enabled and
//!   captures the resulting tree plus the sequence of focused names. It is the
//!   single harness used by the per-screen conformance tests. Those tests
//!   assert representative controls per workspace plus a cross-screen floor
//!   (at least one named interactive control per screen); they do not claim to
//!   assert every individual widget.
//!
//! No product/vendor name and no private requirements content is present here.

use eframe::egui;

/// Attach an accessible name to an already-added widget.
///
/// This writes only the AccessKit node's label, so the role, value and
/// placeholder egui already published stay intact. In particular a password
/// field keeps its `PasswordInput` role. The name should come from the string
/// bundle via [`crate::i18n::t`], never from an inline literal.
pub fn name(response: &egui::Response, label: &str) {
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(label);
    });
}

/// Attach an accessible name to a text field, preserving its value/placeholder.
pub fn name_text(response: &egui::Response, label: &str) {
    name(response, label);
}

/// Attach an accessible name to a combo box, preserving its value.
pub fn name_combo(response: &egui::Response, label: &str) {
    name(response, label);
}

/// Attach an accessible name to a spin button (drag value/slider).
pub fn name_spin(response: &egui::Response, label: &str) {
    name(response, label);
}

/// Give an `ui.interact` region a complete AccessKit identity.
///
/// Raw interactive regions (for example a clickable link hotspot drawn over a
/// rendered page) have no visible widget and therefore no accessible name,
/// role or description. This helper publishes all three on the region's
/// AccessKit node so screen readers announce it and keyboard users can find
/// and activate it (egui maps Enter/Space on a focused `Sense::click()` region
/// to [`egui::Response::clicked`]).
pub fn interactive(
    response: &egui::Response,
    label: &str,
    role: egui::accesskit::Role,
    description: &str,
) {
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_label(label);
        node.set_role(role);
        node.set_description(description);
    });
}

/// Headless AccessKit test harness shared by every screen/workspace test.
#[cfg(test)]
pub mod test_support {
    use std::collections::BTreeSet;

    use eframe::egui;

    /// One labelled control captured from an AccessKit tree.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Control {
        /// Accessible name (node label).
        pub name: String,
        /// AccessKit role.
        pub role: egui::accesskit::Role,
        /// Checked/unchecked state, when the control exposes one.
        pub toggled: Option<egui::accesskit::Toggled>,
        /// Text/numeric value, when the control exposes one.
        pub value: Option<String>,
        /// Expanded/collapsed state, when the control exposes one.
        pub expanded: Option<bool>,
        /// Accessible description, when the control exposes one.
        pub description: Option<String>,
    }

    /// A complete AccessKit tree plus the ordered names that held focus.
    #[derive(Debug)]
    pub struct Snapshot {
        /// Raw `(id, node)` pairs from the last `TreeUpdate`.
        pub nodes: Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
        /// Accessible name (or value) of the focused node on each frame.
        pub focused: Vec<String>,
    }

    impl Snapshot {
        /// Every accessible name in the tree, including static labels.
        #[must_use]
        pub fn labels(&self) -> Vec<String> {
            self.nodes
                .iter()
                .filter_map(|(_, node)| node.label().map(str::to_owned))
                .collect()
        }

        /// Every static-text value in the tree (egui puts `ui.label` text here).
        #[must_use]
        pub fn values(&self) -> Vec<String> {
            self.nodes
                .iter()
                .filter_map(|(_, node)| node.value().map(str::to_owned))
                .collect()
        }

        /// Whether any node carries `label` as its accessible name or value.
        #[must_use]
        pub fn has_text(&self, label: &str) -> bool {
            self.nodes
                .iter()
                .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
        }

        /// All controls that carry `label` as an accessible name.
        #[must_use]
        pub fn controls_named(&self, label: &str) -> Vec<Control> {
            self.controls()
                .into_iter()
                .filter(|control| control.name == label)
                .collect()
        }

        /// The role of the first control named `label`, if any.
        #[must_use]
        pub fn role_of(&self, label: &str) -> Option<egui::accesskit::Role> {
            self.controls()
                .into_iter()
                .find(|control| control.name == label)
                .map(|control| control.role)
        }

        /// Every labelled interactive control in the tree.
        #[must_use]
        pub fn controls(&self) -> Vec<Control> {
            self.nodes
                .iter()
                .filter_map(|(_, node)| {
                    Some(Control {
                        name: node.label()?.to_owned(),
                        role: node.role(),
                        toggled: node.toggled(),
                        value: node.value().map(str::to_owned),
                        expanded: node.is_expanded(),
                        description: node.description().map(str::to_owned),
                    })
                })
                .collect()
        }

        /// Distinct interactive role names observed in the tree.
        ///
        /// `Role` is not `Ord`, so the debug spelling is used for the set.
        #[must_use]
        pub fn interactive_roles(&self) -> BTreeSet<String> {
            self.controls()
                .into_iter()
                .filter(|control| {
                    !matches!(
                        control.role,
                        egui::accesskit::Role::Label
                            | egui::accesskit::Role::TextRun
                            | egui::accesskit::Role::Window
                    )
                })
                .map(|control| format!("{:?}", control.role))
                .collect()
        }

        /// Distinct accessible names that held keyboard focus.
        #[must_use]
        pub fn reached(&self) -> BTreeSet<String> {
            self.focused.iter().cloned().collect()
        }
    }

    /// Render `steps` headless frames with AccessKit enabled, pressing Tab on
    /// every frame after the first, and return the final tree plus focus trail.
    #[must_use]
    pub fn render_frames<F>(steps: usize, mut render: F) -> Snapshot
    where
        F: FnMut(&mut egui::Ui),
    {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut focused = Vec::new();
        let mut nodes = Vec::new();
        for step in 0..steps {
            let mut events = Vec::new();
            if step > 0 {
                events.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 1800.0),
                )),
                events,
                ..Default::default()
            };
            let output = context.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| render(ui));
            });
            if let Some(update) = output.platform_output.accesskit_update {
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == update.focus) {
                    if let Some(name) = node.label().or_else(|| node.value()) {
                        focused.push(name.to_owned());
                    }
                }
                nodes = update.nodes;
            }
        }
        Snapshot { nodes, focused }
    }

    /// Render `steps` headless frames of a whole-shell `ctx` closure with
    /// AccessKit enabled. Presses Tab on every frame after the first and
    /// returns the final tree plus the focus trail. Used by shell-level tests
    /// that draw surfaces (menu, palette, picker, modals) through
    /// `egui::Context` rather than through a single `Ui`.
    #[must_use]
    pub fn render_context_frames<F>(steps: usize, render: F) -> Snapshot
    where
        F: FnMut(&egui::Context),
    {
        render_context_tabs(steps, true, render)
    }

    /// Render `steps` headless frames of a whole-shell `ctx` closure with
    /// AccessKit enabled and **no** Tab events, capturing the focused node on
    /// each frame. This exposes the *default* focus a dialog requests on its
    /// own (egui applies a `request_focus` one frame after it is issued), as
    /// opposed to [`render_context_frames`] which proves reachability by Tab.
    #[must_use]
    pub fn render_context_focus_frames<F>(steps: usize, render: F) -> Snapshot
    where
        F: FnMut(&egui::Context),
    {
        render_context_tabs(steps, false, render)
    }

    fn render_context_tabs<F>(steps: usize, tab_after_first: bool, mut render: F) -> Snapshot
    where
        F: FnMut(&egui::Context),
    {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut focused = Vec::new();
        let mut nodes = Vec::new();
        for step in 0..steps {
            let mut events = Vec::new();
            if tab_after_first && step > 0 {
                events.push(egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let output = context.run(input, |ctx| render(ctx));
            if let Some(update) = output.platform_output.accesskit_update {
                if let Some((_, node)) = update.nodes.iter().find(|(id, _)| *id == update.focus) {
                    if let Some(name) = node.label().or_else(|| node.value()) {
                        focused.push(name.to_owned());
                    }
                }
                nodes = update.nodes;
            }
        }
        Snapshot { nodes, focused }
    }

    /// Assert that a control named `name` exposes the expected role.
    ///
    /// # Panics
    /// Panics when no control with that name and role is in the tree.
    pub fn assert_named_role(snapshot: &Snapshot, name: &str, role: egui::accesskit::Role) {
        assert_eq!(
            snapshot.role_of(name),
            Some(role),
            "control {name:?} must expose {role:?}; controls: {:?}",
            snapshot.controls()
        );
    }

    /// Assert that a named control publishes an accessible description.
    ///
    /// # Panics
    /// Panics when no control with that name exposes the description.
    pub fn assert_description(snapshot: &Snapshot, name: &str, expected: &str) {
        assert!(
            snapshot
                .controls_named(name)
                .iter()
                .any(|control| control.description.as_deref() == Some(expected)),
            "control {name:?} must expose description {expected:?}; controls: {:?}",
            snapshot.controls()
        );
    }

    /// Assert that a named control exposes a checked/unchecked state.
    ///
    /// # Panics
    /// Panics when no control with that name exposes the state.
    pub fn assert_toggled(snapshot: &Snapshot, name: &str, toggled: egui::accesskit::Toggled) {
        assert!(
            snapshot
                .controls_named(name)
                .iter()
                .any(|control| control.toggled == Some(toggled)),
            "control {name:?} must expose {toggled:?}; controls: {:?}",
            snapshot.controls()
        );
    }

    /// Assert that keyboard focus reached `name`.
    ///
    /// # Panics
    /// Panics when Tab never focused a control with that name.
    pub fn assert_reached(snapshot: &Snapshot, name: &str) {
        assert!(
            snapshot.reached().contains(name),
            "Tab must reach {name:?}; focused: {:?}",
            snapshot.focused
        );
    }

    /// Assert that a named control exposes a specific text/numeric value.
    ///
    /// # Panics
    /// Panics when no control with that name publishes the expected value.
    pub fn assert_value(snapshot: &Snapshot, name: &str, expected: &str) {
        assert!(
            snapshot
                .controls_named(name)
                .iter()
                .any(|control| control.value.as_deref() == Some(expected)),
            "control {name:?} must expose value {expected:?}; controls: {:?}",
            snapshot.controls()
        );
    }

    /// Assert that a named control publishes an expanded/collapsed state.
    ///
    /// # Panics
    /// Panics when no control with that name exposes the expected state.
    pub fn assert_expanded(snapshot: &Snapshot, name: &str, expanded: bool) {
        assert!(
            snapshot
                .controls_named(name)
                .iter()
                .any(|control| control.expanded == Some(expanded)),
            "control {name:?} must expose expanded={expanded}; controls: {:?}",
            snapshot.controls()
        );
    }
}
