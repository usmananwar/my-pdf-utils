//! Outline (bookmark) tree built from the engine's flattened entries.
//!
//! The engine reports outline entries in display order with a nesting
//! level; the reader needs a real tree so the panel can expand and collapse
//! branches and jump to a page. Entries whose destination did not resolve
//! stay in the tree (so the user sees the bookmark) but carry no page.

use mpdfu_engine::OutlineEntry;

/// One outline node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineNode {
    /// Bookmark title as stored in the document.
    pub title: String,
    /// 1-based target page, when the destination resolved.
    pub page: Option<u32>,
    /// Source nesting level (1-based, from the document).
    pub level: u32,
    /// Indices of child nodes in the owning tree.
    pub children: Vec<usize>,
}

/// Flattened outline entries arranged as a tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutlineTree {
    nodes: Vec<OutlineNode>,
    roots: Vec<usize>,
}

impl OutlineTree {
    /// Build the tree from flattened engine entries.
    #[must_use]
    pub fn from_entries(entries: &[OutlineEntry]) -> Self {
        let mut tree = Self::default();
        // Stack of (source level, node index) for the current branch.
        let mut stack: Vec<(u32, usize)> = Vec::new();
        for entry in entries {
            let index = tree.nodes.len();
            tree.nodes.push(OutlineNode {
                title: entry.title.clone(),
                page: entry.page_number,
                level: entry.level,
                children: Vec::new(),
            });
            while stack.last().is_some_and(|(level, _)| *level >= entry.level) {
                stack.pop();
            }
            if let Some((_, parent)) = stack.last().copied() {
                if let Some(node) = tree.nodes.get_mut(parent) {
                    node.children.push(index);
                }
            } else {
                tree.roots.push(index);
            }
            stack.push((entry.level, index));
        }
        tree
    }

    /// Root node indices in display order.
    #[must_use]
    pub fn roots(&self) -> &[usize] {
        &self.roots
    }

    /// Look one node up.
    #[must_use]
    pub fn node(&self, index: usize) -> Option<&OutlineNode> {
        self.nodes.get(index)
    }

    /// Number of nodes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the outline is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Entries visible with `collapsed` branches hidden, as
    /// `(node index, depth)` in display order.
    #[must_use]
    pub fn visible(&self, collapsed: &std::collections::BTreeSet<usize>) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for root in &self.roots {
            self.visit(*root, 0, collapsed, &mut out);
        }
        out
    }

    fn visit(
        &self,
        index: usize,
        depth: usize,
        collapsed: &std::collections::BTreeSet<usize>,
        out: &mut Vec<(usize, usize)>,
    ) {
        let Some(node) = self.nodes.get(index) else {
            return;
        };
        out.push((index, depth));
        if collapsed.contains(&index) {
            return;
        }
        for child in &node.children {
            self.visit(*child, depth + 1, collapsed, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OutlineTree;
    use mpdfu_engine::OutlineEntry;
    use std::collections::BTreeSet;

    fn entry(title: &str, page: Option<u32>, level: u32) -> OutlineEntry {
        OutlineEntry {
            title: title.to_owned(),
            page_number: page,
            level,
        }
    }

    #[test]
    fn flat_entries_become_a_nested_tree() {
        let tree = OutlineTree::from_entries(&[
            entry("One", Some(1), 1),
            entry("One A", Some(2), 2),
            entry("One A i", Some(3), 3),
            entry("One B", None, 2),
            entry("Two", Some(9), 1),
        ]);
        assert_eq!(tree.len(), 5);
        assert_eq!(tree.roots(), &[0, 4]);
        assert_eq!(
            tree.node(0).map(|node| node.children.as_slice()),
            Some(&[1usize, 3][..])
        );
        assert_eq!(
            tree.node(1).map(|node| node.children.as_slice()),
            Some(&[2][..])
        );
        assert_eq!(tree.node(3).map(|node| node.page), Some(None));
        let visible = tree.visible(&BTreeSet::new());
        assert_eq!(visible, vec![(0, 0), (1, 1), (2, 2), (3, 1), (4, 0)]);
        let mut collapsed = BTreeSet::new();
        collapsed.insert(0);
        assert_eq!(tree.visible(&collapsed), vec![(0, 0), (4, 0)]);
    }

    #[test]
    fn level_jumps_are_clamped_by_the_stack() {
        let tree = OutlineTree::from_entries(&[entry("A", Some(1), 1), entry("B", Some(2), 3)]);
        assert_eq!(tree.roots(), &[0]);
        assert_eq!(
            tree.node(0).map(|node| node.children.as_slice()),
            Some(&[1][..])
        );
    }

    #[test]
    fn empty_outline_is_empty() {
        let tree = OutlineTree::from_entries(&[]);
        assert!(tree.is_empty());
        assert!(tree.visible(&BTreeSet::new()).is_empty());
        assert_eq!(tree.node(0), None);
    }
}
