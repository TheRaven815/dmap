//! Pure-Rust virtualized directory tree model, expand/collapse state, keyboard navigation,
//! instant filtering, breadcrumb zoom navigation, and flat file view ranking.

use dmap_core::{
    ExtId, NodeFlags, NodeId, SizeMetric, SortColumn, TreeArena, contains_ascii_case_insensitive,
};
use rustc_hash::FxHashSet;

/// Scope preset for the flat "En Büyük Dosyalar" view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FlatFileScope {
    #[default]
    Top1000,
    Top10000,
    All,
}

impl FlatFileScope {
    pub const fn limit(self) -> Option<usize> {
        match self {
            Self::Top1000 => Some(1_000),
            Self::Top10000 => Some(10_000),
            Self::All => None,
        }
    }

    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Top1000 => "İlk 1.000",
            Self::Top10000 => "İlk 10.000",
            Self::All => "Tüm Dosyalar",
        }
    }
}

/// Sortable columns for flat file tables ("En Büyük Dosyalar" and "Arama Sonuçları").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FlatSortColumn {
    #[default]
    AllocatedSize,
    LogicalSize,
    Name,
    Extension,
    Mtime,
}

impl From<SizeMetric> for FlatSortColumn {
    #[inline]
    fn from(metric: SizeMetric) -> Self {
        match metric {
            SizeMetric::Allocated => Self::AllocatedSize,
            SizeMetric::Logical => Self::LogicalSize,
        }
    }
}

/// A single flattened row currently visible in the virtualized directory tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleRow {
    pub node_id: NodeId,
    pub depth: u16,
    pub has_children: bool,
    pub is_expanded: bool,
}

/// Virtualized tree view state supporting millions of nodes in constant frame time.
#[derive(Debug, Clone)]
pub struct TreeViewModel {
    /// Active root displayed at depth 0 (defaults to `arena.root()`; changes on Zoom-In).
    root_node: NodeId,
    /// Dense expansion bitset indexed by `NodeId::index()` for O(1) lookup with zero hashing.
    expanded: Vec<bool>,
    /// Flattened visible rows rendered by `ScrollArea::show_rows`.
    visible_rows: Vec<VisibleRow>,
    /// Currently selected primary node.
    selected: Option<NodeId>,
    /// Multi-selection set (`Ctrl+Click`, `Shift+Click`). When empty, `selected` alone is active.
    selected_set: FxHashSet<NodeId>,
    /// Anchor node used for contiguous `Shift+Click` range selection.
    selection_anchor: Option<NodeId>,
    /// Cached row index of `selected` inside `visible_rows` (if currently visible).
    selected_row_idx: Option<usize>,
    /// Active sort column applied to `TreeArena` children.
    sort_column: SortColumn,
    /// Active sort direction (`true` = descending).
    sort_descending: bool,
    /// Active filter flag (`true` when either a text filter or external multi-criteria mask is active).
    filter_active: bool,
    /// Active lowercase filter query (used by direct `set_filter` calls / unit tests).
    filter_query_lower: String,
    /// Dense mask of nodes matching the filter or lying on the path to a matching descendant.
    filter_mask: Vec<bool>,
    /// Count of nodes directly matching the active filter (excluding ancestor-only folders).
    filter_match_count: usize,
    /// One-shot flag telling the UI to scroll the selected row into view.
    pending_scroll_to_selected: bool,
}

impl Default for TreeViewModel {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeViewModel {
    pub fn new() -> Self {
        Self {
            root_node: NodeId::NONE,
            expanded: Vec::new(),
            visible_rows: Vec::new(),
            selected: None,
            selected_set: FxHashSet::default(),
            selection_anchor: None,
            selected_row_idx: None,
            sort_column: SortColumn::AllocatedSize,
            sort_descending: true,
            filter_active: false,
            filter_query_lower: String::new(),
            filter_mask: Vec::new(),
            filter_match_count: 0,
            pending_scroll_to_selected: false,
        }
    }

    /// Initializes the tree model for a freshly completed `TreeArena`.
    pub fn reset_for_arena(&mut self, arena: &TreeArena, sort_metric: SizeMetric) {
        self.root_node = arena.root();
        self.expanded.clear();
        self.expanded.resize(arena.len(), false);
        self.sort_column = sort_metric.into();
        self.sort_descending = true;
        self.filter_active = false;
        self.filter_query_lower.clear();
        self.filter_mask.clear();
        self.filter_match_count = 0;

        self.selected_set.clear();
        if self.root_node.is_some() && self.root_node.index() < self.expanded.len() {
            // Auto-expand root so the user immediately sees top-level directories.
            self.expanded[self.root_node.index()] = true;
            self.selected = Some(self.root_node);
            self.selection_anchor = Some(self.root_node);
            self.selected_set.insert(self.root_node);
        } else {
            self.selected = None;
            self.selection_anchor = None;
        }

        self.rebuild_visible_rows(arena);
        self.pending_scroll_to_selected = true;
    }

    #[inline]
    pub fn visible_rows(&self) -> &[VisibleRow] {
        &self.visible_rows
    }

    #[inline]
    pub fn root_node(&self) -> NodeId {
        self.root_node
    }

    #[inline]
    pub fn selected(&self) -> Option<NodeId> {
        self.selected
    }

    #[inline]
    pub fn is_node_selected(&self, id: NodeId) -> bool {
        self.selected == Some(id) || self.selected_set.contains(&id)
    }

    #[inline]
    pub fn selection_count(&self) -> usize {
        if !self.selected_set.is_empty() {
            self.selected_set.len()
        } else if self.selected.is_some() {
            1
        } else {
            0
        }
    }

    /// Returns all currently selected nodes (primary first, followed by any additional multi-selected nodes).
    pub fn selected_nodes(&self) -> Vec<NodeId> {
        let mut out = Vec::with_capacity(self.selected_set.len().max(1));
        if let Some(primary) = self.selected {
            out.push(primary);
        }
        let mut rest: Vec<NodeId> = self
            .selected_set
            .iter()
            .copied()
            .filter(|&id| Some(id) != self.selected)
            .collect();
        rest.sort_unstable();
        out.extend(rest);
        out
    }

    /// Selects a single node exclusively, clearing any previous multi-selection.
    pub fn select_single(&mut self, id: NodeId) {
        self.selected_set.clear();
        self.selected_set.insert(id);
        self.selected = Some(id);
        self.selection_anchor = Some(id);
        self.sync_selected_row_idx();
    }

    /// Handles `Ctrl+Click`: toggles `id` inside the multi-selection set.
    pub fn toggle_select_node(&mut self, id: NodeId) {
        if self.selected_set.is_empty()
            && let Some(prev) = self.selected
        {
            self.selected_set.insert(prev);
        }

        if self.selected_set.contains(&id) {
            if self.selected_set.len() > 1 {
                self.selected_set.remove(&id);
                if self.selected == Some(id) {
                    self.selected = self.selected_set.iter().copied().next();
                }
            } else {
                self.selected = Some(id);
            }
        } else {
            self.selected_set.insert(id);
            self.selected = Some(id);
            self.selection_anchor = Some(id);
        }
        self.sync_selected_row_idx();
    }

    /// Handles `Shift+Click` inside an ordered slice of visible node IDs.
    pub fn select_range_in_nodes(&mut self, ordered: &[NodeId], clicked_idx: usize, additive: bool) {
        let Some(&clicked_id) = ordered.get(clicked_idx) else {
            return;
        };
        let anchor_id = self.selection_anchor.or(self.selected);
        let anchor_idx = anchor_id
            .and_then(|a| ordered.iter().position(|&id| id == a))
            .unwrap_or(clicked_idx);

        if !additive {
            self.selected_set.clear();
        }
        let (lo, hi) = if anchor_idx <= clicked_idx {
            (anchor_idx, clicked_idx)
        } else {
            (clicked_idx, anchor_idx)
        };
        for &id in &ordered[lo..=hi] {
            self.selected_set.insert(id);
        }
        self.selected = Some(clicked_id);
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(ordered[anchor_idx]);
        }
        self.sync_selected_row_idx();
    }

    /// Handles `Shift+Click` directly in the virtualized Directory Tree rows.
    pub fn select_visible_row_range(&mut self, clicked_row_idx: usize, additive: bool) {
        let Some(clicked_row) = self.visible_rows.get(clicked_row_idx) else {
            return;
        };
        let clicked_id = clicked_row.node_id;
        let anchor_id = self.selection_anchor.or(self.selected);
        let anchor_idx = anchor_id
            .and_then(|a| self.visible_rows.iter().position(|r| r.node_id == a))
            .unwrap_or(clicked_row_idx);

        if !additive {
            self.selected_set.clear();
        }
        let (lo, hi) = if anchor_idx <= clicked_row_idx {
            (anchor_idx, clicked_row_idx)
        } else {
            (clicked_row_idx, anchor_idx)
        };
        for row in &self.visible_rows[lo..=hi] {
            self.selected_set.insert(row.node_id);
        }
        self.selected = Some(clicked_id);
        self.selected_row_idx = Some(clicked_row_idx);
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.visible_rows[anchor_idx].node_id);
        }
    }

    /// Prepares selection when opening a context menu on `id`: preserves existing multi-selection
    /// if `id` is already part of it, otherwise switches to `id` alone.
    pub fn prepare_context_menu_selection(&mut self, id: NodeId) {
        if !self.is_node_selected(id) {
            self.select_single(id);
        } else {
            self.selected = Some(id);
            self.sync_selected_row_idx();
        }
    }

    /// Removes soft-deleted or out-of-bounds nodes from selection and zoom state after an
    /// incremental delete or subtree rescan, then rebuilds `visible_rows`.
    pub fn prune_deleted_and_refresh(&mut self, arena: &TreeArena) {
        let is_live = |id: NodeId| -> bool {
            id.is_some()
                && id.index() < arena.len()
                && !arena[id].flags.contains(NodeFlags::DELETED)
        };

        if !is_live(self.root_node) {
            self.root_node = arena.root();
        }
        self.selected_set.retain(|&id| is_live(id));
        if self.selection_anchor.is_some_and(|id| !is_live(id)) {
            self.selection_anchor = None;
        }
        if self.selected.is_some_and(|id| !is_live(id)) {
            self.selected = self.selected_set.iter().copied().next().or_else(|| {
                if is_live(self.root_node) {
                    Some(self.root_node)
                } else {
                    None
                }
            });
            if let Some(sel) = self.selected {
                self.selected_set.insert(sel);
            }
        }
        self.rebuild_visible_rows(arena);
    }

    #[inline]
    pub fn selected_row_idx(&self) -> Option<usize> {
        self.selected_row_idx
    }

    #[inline]
    pub fn sort_column(&self) -> SortColumn {
        self.sort_column
    }

    #[inline]
    pub fn sort_descending(&self) -> bool {
        self.sort_descending
    }

    #[inline]
    pub fn is_filter_active(&self) -> bool {
        self.filter_active
    }

    #[inline]
    pub fn filter_match_count(&self) -> usize {
        self.filter_match_count
    }

    #[inline]
    pub fn take_pending_scroll_to_selected(&mut self) -> bool {
        std::mem::take(&mut self.pending_scroll_to_selected)
    }

    #[cfg(test)]
    #[inline]
    pub fn is_expanded(&self, id: NodeId) -> bool {
        id.is_some() && self.expanded.get(id.index()).copied().unwrap_or(false)
    }

    /// Selects a visible row exclusively by its index in `visible_rows`.
    pub fn select_row(&mut self, row_idx: usize) {
        if let Some(row) = self.visible_rows.get(row_idx) {
            self.selected_set.clear();
            self.selected_set.insert(row.node_id);
            self.selected = Some(row.node_id);
            self.selection_anchor = Some(row.node_id);
            self.selected_row_idx = Some(row_idx);
        }
    }

    /// Updates the instant search filter synchronously (substring mode) and rebuilds visible rows.
    #[cfg(test)]
    pub fn set_filter(&mut self, query: &str, arena: &TreeArena) {
        let lower = query.trim().to_ascii_lowercase();
        if lower == self.filter_query_lower && self.filter_active == !lower.is_empty() {
            return;
        }
        self.filter_query_lower = lower;
        self.filter_active = !self.filter_query_lower.is_empty();
        self.recompute_filter_mask(arena);
        self.rebuild_visible_rows(arena);
    }

    /// Applies an externally computed multi-criteria filter mask from the background search worker.
    pub fn apply_external_filter_mask(
        &mut self,
        mask: Vec<bool>,
        match_count: usize,
        arena: &TreeArena,
    ) {
        self.filter_query_lower.clear();
        self.filter_active = true;
        self.filter_mask = mask;
        self.filter_match_count = match_count;
        self.rebuild_visible_rows(arena);
    }

    /// Clears any active text or external filter mask and restores normal directory tree visibility.
    pub fn clear_filter(&mut self, arena: &TreeArena) {
        if !self.filter_active && self.filter_mask.is_empty() {
            return;
        }
        self.filter_active = false;
        self.filter_query_lower.clear();
        self.filter_mask.clear();
        self.filter_match_count = 0;
        self.rebuild_visible_rows(arena);
    }

    /// Re-sorts the arena by `column` (toggling direction if clicking the active column)
    /// and rebuilds the visible rows preserving expansion and selection.
    pub fn toggle_or_set_sort(&mut self, column: SortColumn, arena: &mut TreeArena) {
        if self.sort_column == column {
            self.sort_descending = !self.sort_descending;
        } else {
            self.sort_column = column;
            // Names default ascending (A -> Z); numeric columns default descending (largest/newest first).
            self.sort_descending = !matches!(column, SortColumn::Name);
        }
        arena.sort_children_by(self.sort_column, self.sort_descending);
        self.rebuild_visible_rows(arena);
    }

    /// Applies an explicit sort column and direction (used when toggling Allocated vs Logical size).
    pub fn set_sort(&mut self, column: SortColumn, descending: bool, arena: &mut TreeArena) {
        if self.sort_column == column && self.sort_descending == descending {
            return;
        }
        self.sort_column = column;
        self.sort_descending = descending;
        arena.sort_children_by(column, descending);
        self.rebuild_visible_rows(arena);
    }

    /// Rebuilds the flattened `visible_rows` list iteratively (zero recursion).
    pub fn rebuild_visible_rows(&mut self, arena: &TreeArena) {
        self.visible_rows.clear();
        if self.root_node.is_none() || self.root_node.index() >= arena.len() {
            self.selected_row_idx = None;
            return;
        }

        if self.expanded.len() != arena.len() {
            self.expanded.resize(arena.len(), false);
        }

        let filter_active = self.is_filter_active();
        if filter_active && self.filter_mask.len() != arena.len() {
            if !self.filter_query_lower.is_empty() {
                self.recompute_filter_mask(arena);
            } else {
                self.filter_mask.resize(arena.len(), false);
            }
        }

        // Stack holds `(node_id, depth)`. Push children in reverse so index 0 is popped first.
        let mut stack: Vec<(NodeId, u16)> = Vec::with_capacity(256);
        stack.push((self.root_node, 0));

        while let Some((node_id, depth)) = stack.pop() {
            let idx = node_id.index();
            let node = &arena[node_id];
            if node.flags.contains(NodeFlags::DELETED) {
                continue;
            }
            if filter_active && !self.filter_mask[idx] {
                continue;
            }

            let children = arena.children(node_id);
            let has_visible_children = if filter_active {
                children.iter().any(|&c| {
                    let ci = c.index();
                    !arena[c].flags.contains(NodeFlags::DELETED) && self.filter_mask[ci]
                })
            } else {
                children
                    .iter()
                    .any(|&c| !arena[c].flags.contains(NodeFlags::DELETED))
            };

            // When a filter is active, auto-expand matching branches so results are immediately visible.
            let is_expanded = if filter_active {
                has_visible_children
            } else {
                has_visible_children && self.expanded[idx]
            };

            self.visible_rows.push(VisibleRow {
                node_id,
                depth,
                has_children: has_visible_children,
                is_expanded,
            });

            if is_expanded {
                let next_depth = depth.saturating_add(1);
                for &child_id in children.iter().rev() {
                    let ci = child_id.index();
                    if arena[child_id].flags.contains(NodeFlags::DELETED) {
                        continue;
                    }
                    if filter_active && !self.filter_mask[ci] {
                        continue;
                    }
                    stack.push((child_id, next_depth));
                }
            }
        }

        self.sync_selected_row_idx();
    }

    /// Toggles expand/collapse for the row at `row_idx`.
    ///
    /// When no search filter is active, updates `visible_rows` locally via `splice`/`drain`
    /// instead of rebuilding the entire tree.
    pub fn toggle_expand_at(&mut self, row_idx: usize, arena: &TreeArena) {
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if !row.has_children {
            return;
        }
        if row.is_expanded {
            self.collapse_at(row_idx, arena);
        } else {
            self.expand_at(row_idx, arena);
        }
    }

    /// Expands the visible row at `row_idx`.
    pub fn expand_at(&mut self, row_idx: usize, arena: &TreeArena) {
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if !row.has_children || row.is_expanded || self.is_filter_active() {
            return;
        }
        let idx = row.node_id.index();
        self.expanded[idx] = true;
        self.visible_rows[row_idx].is_expanded = true;

        // Collect all currently-expanded descendants of this row iteratively.
        let mut inserted = Vec::new();
        let mut stack: Vec<(NodeId, u16)> = Vec::new();
        let child_depth = row.depth.saturating_add(1);
        for &child_id in arena.children(row.node_id).iter().rev() {
            if !arena[child_id].flags.contains(NodeFlags::DELETED) {
                stack.push((child_id, child_depth));
            }
        }

        while let Some((cid, depth)) = stack.pop() {
            let children = arena.children(cid);
            let has_children = children
                .iter()
                .any(|&c| !arena[c].flags.contains(NodeFlags::DELETED));
            let is_expanded = has_children && self.expanded[cid.index()];
            inserted.push(VisibleRow {
                node_id: cid,
                depth,
                has_children,
                is_expanded,
            });
            if is_expanded {
                let next_depth = depth.saturating_add(1);
                for &grandchild in children.iter().rev() {
                    if !arena[grandchild].flags.contains(NodeFlags::DELETED) {
                        stack.push((grandchild, next_depth));
                    }
                }
            }
        }

        let insert_pos = row_idx + 1;
        self.visible_rows
            .splice(insert_pos..insert_pos, inserted);
        self.sync_selected_row_idx();
    }

    /// Collapses the visible row at `row_idx`, removing its visible descendants in O(descendants).
    pub fn collapse_at(&mut self, row_idx: usize, _arena: &TreeArena) {
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if !row.is_expanded || self.is_filter_active() {
            return;
        }
        self.expanded[row.node_id.index()] = false;
        self.visible_rows[row_idx].is_expanded = false;

        let start = row_idx + 1;
        let mut end = start;
        while end < self.visible_rows.len() && self.visible_rows[end].depth > row.depth {
            end += 1;
        }
        if end > start {
            // If selection lived inside the collapsed subtree, move selection to this collapsed row.
            if let Some(sel_idx) = self.selected_row_idx
                && sel_idx >= start
                && sel_idx < end
            {
                self.selected = Some(row.node_id);
                self.selected_row_idx = Some(row_idx);
            }
            self.visible_rows.drain(start..end);
        }
        self.sync_selected_row_idx();
    }

    /// Expands all ancestors of `target` so it becomes visible, selects it, and requests scroll.
    pub fn reveal_node(&mut self, target: NodeId, arena: &TreeArena) -> Option<usize> {
        if target.is_none() || target.index() >= arena.len() {
            return None;
        }
        // If target is outside the currently zoomed subtree, reset zoom to the full arena root.
        if !self.is_descendant_or_same(target, self.root_node, arena) {
            self.root_node = arena.root();
        }
        if self.expanded.len() != arena.len() {
            self.expanded.resize(arena.len(), false);
        }

        // Walk ancestors up to `root_node` and mark each expanded.
        let mut curr = arena[target].parent;
        let mut guard = 0usize;
        while curr.is_some() && guard < 4096 {
            guard += 1;
            self.expanded[curr.index()] = true;
            if curr == self.root_node {
                break;
            }
            curr = arena[curr].parent;
        }

        self.selected_set.clear();
        self.selected_set.insert(target);
        self.selected = Some(target);
        self.selection_anchor = Some(target);
        self.rebuild_visible_rows(arena);
        self.pending_scroll_to_selected = true;
        self.selected_row_idx
    }

    /// Zooms the view so `dir_id` becomes the displayed root at depth 0.
    pub fn zoom_into(&mut self, dir_id: NodeId, arena: &TreeArena) {
        if dir_id.is_none() || dir_id.index() >= arena.len() || !arena[dir_id].is_dir() {
            return;
        }
        self.root_node = dir_id;
        if self.expanded.len() != arena.len() {
            self.expanded.resize(arena.len(), false);
        }
        self.expanded[dir_id.index()] = true;
        self.selected_set.clear();
        self.selected_set.insert(dir_id);
        self.selected = Some(dir_id);
        self.selection_anchor = Some(dir_id);
        self.rebuild_visible_rows(arena);
        self.pending_scroll_to_selected = true;
    }

    /// Zooms out one level to `root_node`'s parent, if not already at `arena.root()`.
    pub fn zoom_out(&mut self, arena: &TreeArena) {
        if self.root_node.is_none() || self.root_node == arena.root() {
            return;
        }
        let parent = arena[self.root_node].parent;
        if parent.is_some() {
            let prev_root = self.root_node;
            self.root_node = parent;
            self.expanded[parent.index()] = true;
            self.selected_set.clear();
            self.selected_set.insert(prev_root);
            self.selected = Some(prev_root);
            self.selection_anchor = Some(prev_root);
            self.rebuild_visible_rows(arena);
            self.pending_scroll_to_selected = true;
        }
    }

    /// Returns the breadcrumb path from `arena.root()` down to `self.root_node`.
    pub fn breadcrumb_chain(&self, arena: &TreeArena) -> Vec<NodeId> {
        let mut chain = Vec::new();
        if self.root_node.is_none() || self.root_node.index() >= arena.len() {
            return chain;
        }
        let mut curr = self.root_node;
        let mut guard = 0usize;
        while curr.is_some() && guard < 4096 {
            guard += 1;
            chain.push(curr);
            if curr == arena.root() {
                break;
            }
            curr = arena[curr].parent;
        }
        chain.reverse();
        chain
    }

    // --- Keyboard Navigation ---

    pub fn select_next(&mut self) {
        if self.visible_rows.is_empty() {
            return;
        }
        let next = match self.selected_row_idx {
            Some(idx) => (idx + 1).min(self.visible_rows.len() - 1),
            None => 0,
        };
        self.select_row(next);
        self.pending_scroll_to_selected = true;
    }

    pub fn select_prev(&mut self) {
        if self.visible_rows.is_empty() {
            return;
        }
        let prev = match self.selected_row_idx {
            Some(idx) => idx.saturating_sub(1),
            None => 0,
        };
        self.select_row(prev);
        self.pending_scroll_to_selected = true;
    }

    pub fn select_page_down(&mut self, page_rows: usize) {
        if self.visible_rows.is_empty() {
            return;
        }
        let step = page_rows.max(1);
        let next = match self.selected_row_idx {
            Some(idx) => (idx + step).min(self.visible_rows.len() - 1),
            None => 0,
        };
        self.select_row(next);
        self.pending_scroll_to_selected = true;
    }

    pub fn select_page_up(&mut self, page_rows: usize) {
        if self.visible_rows.is_empty() {
            return;
        }
        let step = page_rows.max(1);
        let prev = match self.selected_row_idx {
            Some(idx) => idx.saturating_sub(step),
            None => 0,
        };
        self.select_row(prev);
        self.pending_scroll_to_selected = true;
    }

    pub fn select_first(&mut self) {
        if !self.visible_rows.is_empty() {
            self.select_row(0);
            self.pending_scroll_to_selected = true;
        }
    }

    pub fn select_last(&mut self) {
        if !self.visible_rows.is_empty() {
            self.select_row(self.visible_rows.len() - 1);
            self.pending_scroll_to_selected = true;
        }
    }

    /// Right Arrow: expand if collapsed directory, otherwise move down to first child.
    pub fn handle_key_right(&mut self, arena: &TreeArena) {
        let Some(row_idx) = self.selected_row_idx else {
            self.select_first();
            return;
        };
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if !row.has_children {
            return;
        }
        if !row.is_expanded {
            self.expand_at(row_idx, arena);
            self.pending_scroll_to_selected = true;
        } else if row_idx + 1 < self.visible_rows.len()
            && self.visible_rows[row_idx + 1].depth > row.depth
        {
            self.select_row(row_idx + 1);
            self.pending_scroll_to_selected = true;
        }
    }

    /// Left Arrow: collapse if expanded directory, otherwise jump up to parent row.
    pub fn handle_key_left(&mut self, arena: &TreeArena) {
        let Some(row_idx) = self.selected_row_idx else {
            return;
        };
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if row.is_expanded && !self.is_filter_active() {
            self.collapse_at(row_idx, arena);
            self.pending_scroll_to_selected = true;
        } else if row.depth > 0 {
            let parent_id = arena[row.node_id].parent;
            if parent_id.is_some()
                && let Some(parent_row) = self
                    .visible_rows
                    .iter()
                    .take(row_idx)
                    .rposition(|r| r.node_id == parent_id)
            {
                self.select_row(parent_row);
                self.pending_scroll_to_selected = true;
            }
        }
    }

    /// Enter key: if `zoom` is true and node is a directory, zooms into it; otherwise toggles expand.
    pub fn handle_key_enter(&mut self, arena: &TreeArena, zoom: bool) {
        let Some(row_idx) = self.selected_row_idx else {
            return;
        };
        let Some(&row) = self.visible_rows.get(row_idx) else {
            return;
        };
        if zoom && arena[row.node_id].is_dir() && row.node_id != self.root_node {
            self.zoom_into(row.node_id, arena);
        } else if row.has_children {
            self.toggle_expand_at(row_idx, arena);
        }
    }

    fn sync_selected_row_idx(&mut self) {
        self.selected_row_idx = self.selected.and_then(|sel| {
            self.visible_rows
                .iter()
                .position(|row| row.node_id == sel)
        });
    }

    fn is_descendant_or_same(&self, node: NodeId, ancestor: NodeId, arena: &TreeArena) -> bool {
        let mut curr = node;
        let mut guard = 0usize;
        while curr.is_some() && guard < 4096 {
            guard += 1;
            if curr == ancestor {
                return true;
            }
            curr = arena[curr].parent;
        }
        false
    }

    fn recompute_filter_mask(&mut self, arena: &TreeArena) {
        self.filter_mask.clear();
        self.filter_match_count = 0;
        if self.filter_query_lower.is_empty() || arena.is_empty() {
            return;
        }

        let n = arena.len();
        self.filter_mask.resize(n, false);
        let needle = self.filter_query_lower.as_str();

        // Single linear pass over nodes: mark matching nodes and propagate up to root.
        for idx in 0..n {
            let id = NodeId(idx as u32);
            let node = &arena[id];
            if node.flags.contains(NodeFlags::DELETED) {
                continue;
            }
            let name = arena.name(id);
            if contains_ascii_case_insensitive(name, needle) {
                self.filter_match_count += 1;
                let mut curr = id;
                let mut guard = 0usize;
                while curr.is_some() && guard < 4096 {
                    guard += 1;
                    let ci = curr.index();
                    if self.filter_mask[ci] {
                        break;
                    }
                    self.filter_mask[ci] = true;
                    curr = arena[curr].parent;
                }
            }
        }
    }
}

/// Computes the top `limit` largest non-duplicate, non-virtual files in `arena`.
pub fn compute_top_files(arena: &TreeArena, metric: SizeMetric, limit: usize) -> Vec<NodeId> {
    compute_flat_files(
        arena,
        Some(limit),
        metric.into(),
        true,
        None,
    )
}

/// Builds a flat, sorted list of non-duplicate, non-virtual, non-deleted files across `arena`.
///
/// Uses linear-time `select_nth_unstable_by` when `limit` is set (e.g. Top 1,000 / Top 10,000),
/// or sorts the full file index when `limit` is `None` (`FlatFileScope::All`).
pub fn compute_flat_files(
    arena: &TreeArena,
    limit: Option<usize>,
    sort_col: FlatSortColumn,
    descending: bool,
    ext_filter: Option<ExtId>,
) -> Vec<NodeId> {
    if arena.is_empty() || limit == Some(0) {
        return Vec::new();
    }

    let mut files: Vec<NodeId> = Vec::new();
    for (idx, node) in arena.nodes().iter().enumerate() {
        if node.is_dir()
            || node.is_virtual()
            || node.is_hard_link_dup()
            || node.flags.contains(NodeFlags::DELETED)
        {
            continue;
        }
        if let Some(target_ext) = ext_filter
            && node.ext_id != target_ext
        {
            continue;
        }
        files.push(NodeId(idx as u32));
    }

    if let Some(lim) = limit
        && files.len() > lim
    {
        files.select_nth_unstable_by(lim, |&a, &b| {
            compare_flat_nodes(arena, a, b, sort_col, descending)
        });
        files.truncate(lim);
    }
    sort_flat_node_list(arena, &mut files, sort_col, descending);
    files
}

/// Sorts an existing flat list of `NodeId`s (e.g. Top Files or Search Results) in-place.
pub fn sort_flat_node_list(
    arena: &TreeArena,
    nodes: &mut [NodeId],
    sort_col: FlatSortColumn,
    descending: bool,
) {
    nodes.sort_unstable_by(|&a, &b| compare_flat_nodes(arena, a, b, sort_col, descending));
}

#[inline]
fn compare_flat_nodes(
    arena: &TreeArena,
    a: NodeId,
    b: NodeId,
    sort_col: FlatSortColumn,
    descending: bool,
) -> std::cmp::Ordering {
    let na = &arena[a];
    let nb = &arena[b];

    let ord = match sort_col {
        FlatSortColumn::AllocatedSize => na
            .allocated_size
            .cmp(&nb.allocated_size)
            .then_with(|| na.logical_size.cmp(&nb.logical_size)),
        FlatSortColumn::LogicalSize => na
            .logical_size
            .cmp(&nb.logical_size)
            .then_with(|| na.allocated_size.cmp(&nb.allocated_size)),
        FlatSortColumn::Name => cmp_ascii_ci(arena.name(a), arena.name(b)),
        FlatSortColumn::Extension => {
            let ea = arena.extension(a).unwrap_or("");
            let eb = arena.extension(b).unwrap_or("");
            ea.cmp(eb)
                .then_with(|| na.allocated_size.cmp(&nb.allocated_size))
        }
        FlatSortColumn::Mtime => na
            .mtime
            .cmp(&nb.mtime)
            .then_with(|| na.allocated_size.cmp(&nb.allocated_size)),
    };

    let directed = if descending { ord.reverse() } else { ord };
    directed.then_with(|| a.cmp(&b))
}

#[inline]
fn cmp_ascii_ci(a: &str, b: &str) -> std::cmp::Ordering {
    for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmap_core::NodeInput;

    fn build_sample_arena() -> (TreeArena, NodeId, NodeId, NodeId, NodeId, NodeId) {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let dir_a = arena
            .add_node(NodeInput::dir(root, "Users", 100, NodeFlags::empty()))
            .unwrap();
        let dir_b = arena
            .add_node(NodeInput::dir(root, "Windows", 200, NodeFlags::empty()))
            .unwrap();
        let file_big = arena
            .add_node(NodeInput::file(
                dir_a,
                "movie.mp4",
                50_000,
                53_248,
                300,
                NodeFlags::empty(),
            ))
            .unwrap();
        let file_small = arena
            .add_node(NodeInput::file(
                dir_b,
                "notepad.exe",
                5_000,
                8_192,
                400,
                NodeFlags::empty(),
            ))
            .unwrap();
        arena.aggregate(SizeMetric::Allocated);
        (arena, root, dir_a, dir_b, file_big, file_small)
    }

    #[test]
    fn expand_collapse_and_keyboard_navigation_work() {
        let (arena, root, dir_a, dir_b, file_big, _file_small) = build_sample_arena();
        let mut model = TreeViewModel::new();
        model.reset_for_arena(&arena, SizeMetric::Allocated);

        // Root is auto-expanded: [C:\, Users, Windows]
        assert_eq!(model.visible_rows().len(), 3);
        assert_eq!(model.visible_rows()[0].node_id, root);
        assert_eq!(model.visible_rows()[1].node_id, dir_a);
        assert_eq!(model.visible_rows()[2].node_id, dir_b);

        // ArrowDown -> select Users, ArrowRight -> expand Users
        model.select_next();
        assert_eq!(model.selected(), Some(dir_a));
        model.handle_key_right(&arena);
        assert_eq!(model.visible_rows().len(), 4);
        assert_eq!(model.visible_rows()[2].node_id, file_big);
        assert_eq!(model.visible_rows()[2].depth, 2);

        // ArrowRight again -> move to first child (movie.mp4)
        model.handle_key_right(&arena);
        assert_eq!(model.selected(), Some(file_big));

        // ArrowLeft on leaf -> jump to parent (Users)
        model.handle_key_left(&arena);
        assert_eq!(model.selected(), Some(dir_a));

        // ArrowLeft on expanded dir -> collapse Users
        model.handle_key_left(&arena);
        assert_eq!(model.visible_rows().len(), 3);
        assert!(!model.is_expanded(dir_a));
    }

    #[test]
    fn reveal_zoom_and_filter_work() {
        let (arena, root, dir_a, _dir_b, file_big, file_small) = build_sample_arena();
        let mut model = TreeViewModel::new();
        model.reset_for_arena(&arena, SizeMetric::Allocated);

        // Reveal nested file_small inside collapsed dir_b
        let row = model.reveal_node(file_small, &arena);
        assert!(row.is_some());
        assert_eq!(model.selected(), Some(file_small));

        // Filter for "movie" -> shows C:\ -> Users -> movie.mp4
        model.set_filter("MOVIE", &arena);
        assert_eq!(model.filter_match_count(), 1);
        assert_eq!(model.visible_rows().len(), 3);
        assert_eq!(model.visible_rows()[2].node_id, file_big);

        // Clear filter and zoom into Users
        model.set_filter("", &arena);
        model.zoom_into(dir_a, &arena);
        assert_eq!(model.root_node(), dir_a);
        assert_eq!(model.breadcrumb_chain(&arena), vec![root, dir_a]);
        assert_eq!(model.visible_rows().len(), 2); // Users + movie.mp4

        // Zoom back out
        model.zoom_out(&arena);
        assert_eq!(model.root_node(), root);
    }

    #[test]
    fn computes_top_files_sorted_descending() {
        let (arena, _root, _dir_a, _dir_b, file_big, file_small) = build_sample_arena();
        let top = compute_top_files(&arena, SizeMetric::Allocated, 10);
        assert_eq!(top, vec![file_big, file_small]);

        // Sort ascending by extension: "exe" before "mp4"
        let by_ext = compute_flat_files(&arena, None, FlatSortColumn::Extension, false, None);
        assert_eq!(by_ext, vec![file_small, file_big]);

        // Filter flat list by extension (mp4 only)
        let mp4_id = arena.extensions().get("mp4");
        let only_mp4 = compute_flat_files(&arena, None, FlatSortColumn::AllocatedSize, true, mp4_id);
        assert_eq!(only_mp4, vec![file_big]);
    }

    #[test]
    fn applies_and_clears_external_filter_mask() {
        let (arena, root, _dir_a, dir_b, _file_big, file_small) = build_sample_arena();
        let mut model = TreeViewModel::new();
        model.reset_for_arena(&arena, SizeMetric::Allocated);

        let mut mask = vec![false; arena.len()];
        mask[root.index()] = true;
        mask[dir_b.index()] = true;
        mask[file_small.index()] = true;

        model.apply_external_filter_mask(mask, 1, &arena);
        assert!(model.is_filter_active());
        assert_eq!(model.filter_match_count(), 1);
        assert_eq!(model.visible_rows().len(), 3);
        assert_eq!(model.visible_rows()[2].node_id, file_small);

        model.clear_filter(&arena);
        assert!(!model.is_filter_active());
        assert_eq!(model.visible_rows().len(), 3); // root + Users + Windows
    }

    #[test]
    fn supports_multi_selection_context_menu_and_delete_pruning() {
        let (mut arena, root, dir_a, dir_b, file_big, _file_small) = build_sample_arena();
        let mut model = TreeViewModel::new();
        model.reset_for_arena(&arena, SizeMetric::Allocated);

        // Expand dir_a so rows are: [root, dir_a, file_big, dir_b]
        model.expand_at(1, &arena);
        assert_eq!(model.visible_rows().len(), 4);

        // Plain select dir_a, then Ctrl+Click dir_b
        model.select_row(1);
        model.toggle_select_node(dir_b);
        assert_eq!(model.selection_count(), 2);
        assert!(model.is_node_selected(dir_a));
        assert!(model.is_node_selected(dir_b));

        // Right-clicking an already-selected item keeps multi-selection intact
        model.prepare_context_menu_selection(dir_a);
        assert_eq!(model.selection_count(), 2);
        assert_eq!(model.selected(), Some(dir_a));

        // Shift+Click range from row 1 (dir_a) to row 3 (dir_b) selects rows 1..=3
        model.select_row(1);
        model.select_visible_row_range(3, false);
        assert_eq!(model.selection_count(), 3);
        assert!(model.is_node_selected(file_big));

        // Soft-delete file_big and prune selection cleanly
        let _ = arena.mark_deleted_and_propagate(&[file_big], SortColumn::AllocatedSize, true);
        model.prune_deleted_and_refresh(&arena);
        assert!(!model.is_node_selected(file_big));
        assert_eq!(model.selection_count(), 2);
        assert_eq!(model.visible_rows().len(), 3); // root, dir_b, dir_a (file_big gone)
        assert_eq!(model.root_node(), root);
    }
}
