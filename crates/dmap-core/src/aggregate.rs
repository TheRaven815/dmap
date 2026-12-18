//! Bottom-up tree aggregation, child sorting, extension breakdown statistics,
//! and optional virtual volume space nodes (`[Free Space]`, `[Unknown / Reserved]`).

use std::cmp::Ordering;
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::arena::TreeArena;
use crate::error::Result;
use crate::ext::ExtId;
use crate::node::{Node, NodeFlags, NodeId, NodeInput};
use crate::volume::VolumeInfo;

/// Virtual node label for unallocated free space on a scanned volume.
pub const FREE_SPACE_NODE_NAME: &str = "[Free Space]";
/// Virtual node label for disk space reported as used by the OS but unaccounted for in scanned files
/// (e.g., Volume Shadow Copies, inaccessible directories, filesystem metadata).
pub const UNKNOWN_SPACE_NODE_NAME: &str = "[Unknown / Reserved]";

/// Size metric used for sorting children, extension stats, and treemap layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SizeMetric {
    /// Actual disk space allocated on storage media (cluster-aligned / compressed / sparse-aware).
    #[default]
    Allocated,
    /// Logical file byte length.
    Logical,
}

impl SizeMetric {
    /// Extracts the size value corresponding to this metric from a [`Node`].
    #[inline]
    pub const fn node_size(self, node: &Node) -> u64 {
        match self {
            Self::Allocated => node.allocated_size,
            Self::Logical => node.logical_size,
        }
    }
}

/// Column criterion for sorting directory children in [`TreeArena::sort_children_by`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortColumn {
    #[default]
    AllocatedSize,
    LogicalSize,
    Name,
    ItemCount,
    Mtime,
}

impl From<SizeMetric> for SortColumn {
    #[inline]
    fn from(metric: SizeMetric) -> Self {
        match metric {
            SizeMetric::Allocated => Self::AllocatedSize,
            SizeMetric::Logical => Self::LogicalSize,
        }
    }
}

/// Aggregated statistics for a single interned file extension.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExtStat {
    /// Interned extension ID (`ExtId::NONE` represents extensionless files).
    pub ext_id: ExtId,
    /// Total logical size across all non-duplicate files with this extension.
    pub logical_size: u64,
    /// Total allocated disk size across all non-duplicate files with this extension.
    pub allocated_size: u64,
    /// Number of non-duplicate files with this extension.
    pub file_count: u64,
    /// Percentage (`0.0..=100.0`) of total scanned bytes according to the selected [`SizeMetric`].
    pub percentage: f64,
}

/// Summary produced by [`TreeArena::aggregate`].
#[derive(Debug, Clone, Default)]
pub struct AggregationSummary {
    pub total_logical_bytes: u64,
    pub total_allocated_bytes: u64,
    pub total_files: u64,
    pub total_dirs: u64,
    pub hard_link_duplicates: u64,
    pub ext_stats: Vec<ExtStat>,
}

/// Signed size and item count changes produced by incremental deletion or subtree rescanning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubtreeDelta {
    /// Net change in logical bytes (`new - old`).
    pub delta_logical: i64,
    /// Net change in allocated disk bytes (`new - old`).
    pub delta_allocated: i64,
    /// Net change in total file count (`new - old`).
    pub delta_files: i64,
    /// Net change in total directory count (`new - old`).
    pub delta_dirs: i64,
    /// Number of ancestor directories whose totals and child order were updated.
    pub affected_ancestors: usize,
    /// Number of nodes marked as soft-deleted tombstones.
    pub deleted_nodes: usize,
    /// Number of fresh nodes appended during a subtree splice.
    pub inserted_nodes: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct ExtBucket {
    logical_size: u64,
    allocated_size: u64,
    file_count: u64,
}

impl TreeArena {
    /// Rebuilds the CSR child index, rolls up directory totals (`logical_size`, `allocated_size`,
    /// `file_count`, `dir_count`) in a single non-recursive bottom-up topological pass,
    /// sorts every directory's direct children descending by `metric`, and computes
    /// per-extension breakdown statistics (`ExtStat`).
    ///
    /// Hard-link duplicate files (`NodeFlags::HARD_LINK_DUP`) preserve their own `logical_size`
    /// for UI display, but are excluded from parent directory totals and extension stats to
    /// prevent double counting. Virtual (`NodeFlags::VIRTUAL`) and soft-deleted (`NodeFlags::DELETED`)
    /// nodes are also excluded from real directory roll-ups.
    pub fn aggregate(&mut self, metric: SizeMetric) -> AggregationSummary {
        if self.nodes.is_empty() || self.root.is_none() || self.root.index() >= self.nodes.len() {
            return AggregationSummary::default();
        }

        self.rebuild_children_index();

        let n = self.nodes.len();
        let mut visited = vec![false; n];
        let mut order: Vec<NodeId> = Vec::with_capacity(n);
        let mut queue: VecDeque<NodeId> = VecDeque::with_capacity(1024);

        visited[self.root.index()] = true;
        queue.push_back(self.root);

        while let Some(id) = queue.pop_front() {
            order.push(id);
            let node = &self.nodes[id.index()];
            let start = node.children_start as usize;
            let end = start + node.children_len as usize;
            for &child in &self.child_order[start..end] {
                let c_idx = child.index();
                if c_idx < n && !visited[c_idx] {
                    visited[c_idx] = true;
                    queue.push_back(child);
                }
            }
        }

        // Dense extension accumulator indexed directly by `ext_id.index()` (zero hashing).
        let ext_slot_count = self.extensions.len() + 1; // index 0 = ExtId::NONE
        let mut ext_buckets = vec![ExtBucket::default(); ext_slot_count];
        let mut other_bucket = ExtBucket::default();
        let mut hard_link_duplicates: u64 = 0;

        // Bottom-up pass: children are guaranteed to be processed before their parent.
        for &id in order.iter().rev() {
            let idx = id.index();
            let flags = self.nodes[idx].flags;
            if flags.contains(NodeFlags::DELETED) {
                continue;
            }

            if flags.contains(NodeFlags::DIRECTORY) {
                let start = self.nodes[idx].children_start as usize;
                let end = start + self.nodes[idx].children_len as usize;

                let mut sum_logical: u64 = 0;
                let mut sum_allocated: u64 = 0;
                let mut sum_files: u32 = 0;
                let mut sum_dirs: u32 = 0;

                for &child_id in &self.child_order[start..end] {
                    let child = &self.nodes[child_id.index()];
                    if child.flags.contains(NodeFlags::DELETED)
                        || child.flags.contains(NodeFlags::VIRTUAL)
                    {
                        continue;
                    }

                    if child.is_dir() {
                        sum_logical = sum_logical.saturating_add(child.logical_size);
                        sum_allocated = sum_allocated.saturating_add(child.allocated_size);
                        sum_files = sum_files.saturating_add(child.file_count);
                        sum_dirs = sum_dirs.saturating_add(child.dir_count).saturating_add(1);
                    } else {
                        sum_files = sum_files.saturating_add(1);
                        if !child.is_hard_link_dup() {
                            sum_logical = sum_logical.saturating_add(child.logical_size);
                            sum_allocated = sum_allocated.saturating_add(child.allocated_size);
                        }
                    }
                }

                let dir_node = &mut self.nodes[idx];
                dir_node.logical_size = sum_logical;
                dir_node.allocated_size = sum_allocated;
                dir_node.file_count = sum_files;
                dir_node.dir_count = sum_dirs;

                if end > start + 1 {
                    let nodes_ref = &self.nodes;
                    let slice = &mut self.child_order[start..end];
                    sort_child_slice(slice, nodes_ref, &self.names, metric.into(), true);
                }
            } else if !flags.contains(NodeFlags::VIRTUAL) {
                let node = &self.nodes[idx];
                if node.is_hard_link_dup() {
                    hard_link_duplicates += 1;
                } else {
                    let bucket = if node.ext_id == ExtId::OTHER {
                        &mut other_bucket
                    } else {
                        let slot = node.ext_id.index();
                        if slot < ext_buckets.len() {
                            &mut ext_buckets[slot]
                        } else {
                            &mut other_bucket
                        }
                    };
                    bucket.logical_size = bucket.logical_size.saturating_add(node.logical_size);
                    bucket.allocated_size =
                        bucket.allocated_size.saturating_add(node.allocated_size);
                    bucket.file_count += 1;
                }
            }
        }

        let root_node = &self.nodes[self.root.index()];
        let total_logical_bytes = root_node.logical_size;
        let total_allocated_bytes = root_node.allocated_size;
        let total_files = root_node.file_count as u64;
        let total_dirs = root_node.dir_count as u64;

        let denom = match metric {
            SizeMetric::Allocated => total_allocated_bytes,
            SizeMetric::Logical => total_logical_bytes,
        };

        let ext_stats = finalize_ext_stats(ext_buckets, other_bucket, denom, metric);

        AggregationSummary {
            total_logical_bytes,
            total_allocated_bytes,
            total_files,
            total_dirs,
            hard_link_duplicates,
            ext_stats,
        }
    }

    /// Recomputes per-extension breakdown statistics (`Vec<ExtStat>`) directly from live
    /// non-deleted, non-virtual, non-hard-link-duplicate files in a single cache-friendly pass.
    pub fn recompute_ext_stats(&self, metric: SizeMetric) -> Vec<ExtStat> {
        if self.nodes.is_empty() || self.root.is_none() || self.root.index() >= self.nodes.len() {
            return Vec::new();
        }

        let ext_slot_count = self.extensions.len() + 1;
        let mut ext_buckets = vec![ExtBucket::default(); ext_slot_count];
        let mut other_bucket = ExtBucket::default();

        for node in &self.nodes {
            if node.is_dir()
                || node.is_virtual()
                || node.flags.contains(NodeFlags::DELETED)
                || node.is_hard_link_dup()
            {
                continue;
            }
            let bucket = if node.ext_id == ExtId::OTHER {
                &mut other_bucket
            } else {
                let slot = node.ext_id.index();
                if slot < ext_buckets.len() {
                    &mut ext_buckets[slot]
                } else {
                    &mut other_bucket
                }
            };
            bucket.logical_size = bucket.logical_size.saturating_add(node.logical_size);
            bucket.allocated_size = bucket.allocated_size.saturating_add(node.allocated_size);
            bucket.file_count += 1;
        }

        let root_node = &self.nodes[self.root.index()];
        let denom = metric.node_size(root_node);
        finalize_ext_stats(ext_buckets, other_bucket, denom, metric)
    }

    /// Deduplicates `targets`, drops invalid / virtual / deleted / root nodes, and eliminates any
    /// node whose strict ancestor is already present in `targets`.
    ///
    /// This guarantees batch deletion and delta propagation never double-process nested selections.
    pub fn normalize_target_roots(&self, targets: &[NodeId]) -> Vec<NodeId> {
        let mut candidates: Vec<NodeId> = Vec::with_capacity(targets.len());
        for &id in targets {
            if id.is_none() || id.index() >= self.nodes.len() || id == self.root {
                continue;
            }
            let node = &self.nodes[id.index()];
            if node.is_virtual() || node.flags.contains(NodeFlags::DELETED) {
                continue;
            }
            if !candidates.contains(&id) {
                candidates.push(id);
            }
        }

        if candidates.len() <= 1 {
            return candidates;
        }

        let mut normalized = Vec::with_capacity(candidates.len());
        for &id in &candidates {
            let mut has_selected_ancestor = false;
            let mut cur = self.nodes[id.index()].parent;
            let mut steps = 0usize;
            while cur.is_some() && cur.index() < self.nodes.len() && steps < self.nodes.len() {
                if candidates.contains(&cur) {
                    has_selected_ancestor = true;
                    break;
                }
                let next = self.nodes[cur.index()].parent;
                if next == cur {
                    break;
                }
                cur = next;
                steps += 1;
            }
            if !has_selected_ancestor {
                normalized.push(id);
            }
        }
        normalized
    }

    /// Soft-deletes `targets` (and all of their descendants), compacts removed entries out of their
    /// immediate parent slices, propagates exact negative size/count deltas up to `root`, and
    /// re-sorts only the affected ancestor directories in $O(k \log k)$.
    pub fn mark_deleted_and_propagate(
        &mut self,
        targets: &[NodeId],
        sort_col: SortColumn,
        sort_desc: bool,
    ) -> SubtreeDelta {
        let normalized = self.normalize_target_roots(targets);
        if normalized.is_empty() {
            return SubtreeDelta::default();
        }

        let mut total_d_logical: i128 = 0;
        let mut total_d_allocated: i128 = 0;
        let mut total_d_files: i64 = 0;
        let mut total_d_dirs: i64 = 0;
        let mut deleted_nodes: usize = 0;
        let mut affected_parents: Vec<NodeId> = Vec::new();
        let mut affected_ancestors: Vec<NodeId> = Vec::new();

        for tid in normalized {
            let idx = tid.index();
            let node = self.nodes[idx];
            if node.flags.contains(NodeFlags::DELETED) || node.is_virtual() {
                continue;
            }

            let parent = node.parent;
            let (d_log, d_alloc, d_files, d_dirs) = if node.is_dir() {
                (
                    -(node.logical_size as i128),
                    -(node.allocated_size as i128),
                    -(i64::from(node.file_count)),
                    -(i64::from(node.dir_count) + 1),
                )
            } else if node.is_hard_link_dup() {
                (0i128, 0i128, -1i64, 0i64)
            } else {
                (
                    -(node.logical_size as i128),
                    -(node.allocated_size as i128),
                    -1i64,
                    0i64,
                )
            };

            // Iteratively tombstone `tid` and all non-virtual descendants.
            let mut stack = vec![tid];
            while let Some(cur) = stack.pop() {
                let ci = cur.index();
                if ci >= self.nodes.len() {
                    continue;
                }
                let cnode = self.nodes[ci];
                if cnode.flags.contains(NodeFlags::DELETED) || cnode.is_virtual() {
                    continue;
                }
                if cnode.children_len > 0 {
                    let start = cnode.children_start as usize;
                    let end = start + cnode.children_len as usize;
                    for &child in &self.child_order[start..end] {
                        stack.push(child);
                    }
                }
                let slot = &mut self.nodes[ci];
                slot.flags.insert(NodeFlags::DELETED);
                slot.parent = NodeId::NONE;
                slot.children_len = 0;
                deleted_nodes += 1;
            }

            if parent.is_some() && parent.index() < self.nodes.len() {
                if !affected_parents.contains(&parent) {
                    affected_parents.push(parent);
                }

                // Propagate signed deltas strictly up to root.
                let mut cur = parent;
                let mut steps = 0usize;
                let max_steps = self.nodes.len();
                while cur.is_some() && cur.index() < self.nodes.len() && steps < max_steps {
                    let an = &mut self.nodes[cur.index()];
                    an.logical_size = apply_signed_delta_u64(an.logical_size, d_log);
                    an.allocated_size = apply_signed_delta_u64(an.allocated_size, d_alloc);
                    an.file_count = apply_signed_delta_u32(an.file_count, d_files);
                    an.dir_count = apply_signed_delta_u32(an.dir_count, d_dirs);

                    if !affected_ancestors.contains(&cur) {
                        affected_ancestors.push(cur);
                    }

                    let next = an.parent;
                    if next == cur {
                        break;
                    }
                    cur = next;
                    steps += 1;
                }
            }

            total_d_logical += d_log;
            total_d_allocated += d_alloc;
            total_d_files += d_files;
            total_d_dirs += d_dirs;
        }

        // Compact removed entries out of each immediate parent's child slice in-place.
        for pid in affected_parents {
            self.compact_deleted_children(pid);
        }

        // Re-sort only the affected ancestor directories.
        for &aid in &affected_ancestors {
            self.sort_single_dir_children(aid, sort_col, sort_desc);
        }

        SubtreeDelta {
            delta_logical: total_d_logical.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
            delta_allocated: total_d_allocated.clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                as i64,
            delta_files: total_d_files,
            delta_dirs: total_d_dirs,
            affected_ancestors: affected_ancestors.len(),
            deleted_nodes,
            inserted_nodes: 0,
        }
    }

    /// Replaces the descendants of `target_dir` in-place with the freshly scanned subtree in
    /// `fresh` without rebuilding the entire arena or invalidating `NodeId`s outside `target_dir`.
    ///
    /// Propagates the net `(delta_logical, delta_allocated, delta_files, delta_dirs)` up to
    /// `self.root()` and re-sorts only the newly inserted directories and affected ancestors.
    pub fn splice_rescanned_subtree(
        &mut self,
        target_dir: NodeId,
        fresh: &TreeArena,
        sort_col: SortColumn,
        sort_desc: bool,
    ) -> Result<SubtreeDelta> {
        if target_dir.is_none() || target_dir.index() >= self.nodes.len() {
            return Ok(SubtreeDelta::default());
        }
        let target_node = self.nodes[target_dir.index()];
        if !target_node.is_dir()
            || target_node.is_virtual()
            || target_node.flags.contains(NodeFlags::DELETED)
        {
            return Ok(SubtreeDelta::default());
        }

        let fresh_root = fresh.root();
        if fresh_root.is_none() || fresh_root.index() >= fresh.len() {
            return Ok(SubtreeDelta::default());
        }

        let old_logical = target_node.logical_size;
        let old_allocated = target_node.allocated_size;
        let old_files = target_node.file_count;
        let old_dirs = target_node.dir_count;

        // Preserve any direct virtual children (e.g. `[Free Space]` / `[Unknown / Reserved]` under root).
        let mut preserved_virtuals: Vec<NodeId> = Vec::new();
        let mut old_children_to_delete: Vec<NodeId> = Vec::new();
        {
            let start = target_node.children_start as usize;
            let end = start + target_node.children_len as usize;
            for &cid in &self.child_order[start..end] {
                if cid.index() < self.nodes.len() {
                    if self.nodes[cid.index()].is_virtual() {
                        preserved_virtuals.push(cid);
                    } else {
                        old_children_to_delete.push(cid);
                    }
                }
            }
        }

        // Tombstone all old non-virtual descendants iteratively.
        let mut deleted_nodes = 0usize;
        while let Some(cur) = old_children_to_delete.pop() {
            let ci = cur.index();
            if ci >= self.nodes.len() {
                continue;
            }
            let cnode = self.nodes[ci];
            if cnode.flags.contains(NodeFlags::DELETED) || cnode.is_virtual() {
                continue;
            }
            if cnode.children_len > 0 {
                let start = cnode.children_start as usize;
                let end = start + cnode.children_len as usize;
                for &grandchild in &self.child_order[start..end] {
                    old_children_to_delete.push(grandchild);
                }
            }
            let slot = &mut self.nodes[ci];
            slot.flags.insert(NodeFlags::DELETED);
            slot.parent = NodeId::NONE;
            slot.children_len = 0;
            deleted_nodes += 1;
        }

        // Copy reachable non-virtual, non-deleted descendants of `fresh_root` into `self`.
        let mut id_map = vec![NodeId::NONE; fresh.len()];
        id_map[fresh_root.index()] = target_dir;

        let mut bfs: VecDeque<NodeId> = VecDeque::with_capacity(64);
        let mut fresh_dirs_order: Vec<NodeId> = Vec::with_capacity(32);
        bfs.push_back(fresh_root);

        let mut inserted_nodes = 0usize;
        while let Some(f_parent) = bfs.pop_front() {
            let mapped_parent = id_map[f_parent.index()];
            fresh_dirs_order.push(f_parent);

            for &f_child in fresh.children(f_parent) {
                let f_node = &fresh.nodes[f_child.index()];
                if f_node.flags.contains(NodeFlags::DELETED) || f_node.is_virtual() {
                    continue;
                }
                let child_name = fresh.name(f_child);
                let new_id = self.add_node(NodeInput {
                    parent: mapped_parent,
                    name: child_name,
                    logical_size: f_node.logical_size,
                    allocated_size: f_node.allocated_size,
                    mtime: f_node.mtime,
                    flags: f_node.flags,
                })?;
                self.nodes[new_id.index()].file_count = f_node.file_count;
                self.nodes[new_id.index()].dir_count = f_node.dir_count;
                id_map[f_child.index()] = new_id;
                inserted_nodes += 1;

                if f_node.is_dir() {
                    bfs.push_back(f_child);
                }
            }
        }

        // Append CSR child slices for `target_dir` and every newly inserted directory, then sort each.
        for f_dir in fresh_dirs_order {
            let mapped_dir = id_map[f_dir.index()];
            let start = self.child_order.len() as u32;
            for &f_child in fresh.children(f_dir) {
                let mapped_child = id_map[f_child.index()];
                if mapped_child.is_some() {
                    self.child_order.push(mapped_child);
                }
            }
            if f_dir == fresh_root {
                for &vid in &preserved_virtuals {
                    self.child_order.push(vid);
                }
            }
            let len = (self.child_order.len() as u32) - start;
            let dir_slot = &mut self.nodes[mapped_dir.index()];
            dir_slot.children_start = start;
            dir_slot.children_len = len;
            self.sort_single_dir_children(mapped_dir, sort_col, sort_desc);
        }

        // Update `target_dir` metadata & aggregated totals from `fresh_root`.
        let fr_node = &fresh.nodes[fresh_root.index()];
        let new_logical = fr_node.logical_size;
        let new_allocated = fr_node.allocated_size;
        let new_files = fr_node.file_count;
        let new_dirs = fr_node.dir_count;

        let target_slot = &mut self.nodes[target_dir.index()];
        target_slot.logical_size = new_logical;
        target_slot.allocated_size = new_allocated;
        target_slot.file_count = new_files;
        target_slot.dir_count = new_dirs;
        if fr_node.mtime > 0 {
            target_slot.mtime = fr_node.mtime;
        }
        target_slot.flags = fr_node.flags.union(NodeFlags::DIRECTORY);
        target_slot.flags.remove(NodeFlags::DELETED);

        let d_logical = new_logical as i128 - old_logical as i128;
        let d_allocated = new_allocated as i128 - old_allocated as i128;
        let d_files = i64::from(new_files) - i64::from(old_files);
        let d_dirs = i64::from(new_dirs) - i64::from(old_dirs);

        // Propagate net deltas strictly up the ancestor chain and re-sort each affected ancestor.
        let mut affected_ancestors = 0usize;
        let mut cur = target_node.parent;
        let mut steps = 0usize;
        let max_steps = self.nodes.len();
        while cur.is_some() && cur.index() < self.nodes.len() && steps < max_steps {
            let an = &mut self.nodes[cur.index()];
            an.logical_size = apply_signed_delta_u64(an.logical_size, d_logical);
            an.allocated_size = apply_signed_delta_u64(an.allocated_size, d_allocated);
            an.file_count = apply_signed_delta_u32(an.file_count, d_files);
            an.dir_count = apply_signed_delta_u32(an.dir_count, d_dirs);
            let next = an.parent;

            self.sort_single_dir_children(cur, sort_col, sort_desc);
            affected_ancestors += 1;

            if next == cur {
                break;
            }
            cur = next;
            steps += 1;
        }

        Ok(SubtreeDelta {
            delta_logical: d_logical.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
            delta_allocated: d_allocated.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
            delta_files: d_files,
            delta_dirs: d_dirs,
            affected_ancestors,
            deleted_nodes,
            inserted_nodes,
        })
    }

    fn compact_deleted_children(&mut self, dir: NodeId) {
        let idx = dir.index();
        let len = self.nodes[idx].children_len as usize;
        if len == 0 {
            return;
        }
        let start = self.nodes[idx].children_start as usize;
        let end = start + len;
        let mut write = start;
        for read in start..end {
            let cid = self.child_order[read];
            if cid.index() < self.nodes.len()
                && !self.nodes[cid.index()].flags.contains(NodeFlags::DELETED)
            {
                self.child_order[write] = cid;
                write += 1;
            }
        }
        self.nodes[idx].children_len = (write - start) as u32;
    }

    fn sort_single_dir_children(&mut self, dir: NodeId, column: SortColumn, descending: bool) {
        let idx = dir.index();
        let len = self.nodes[idx].children_len as usize;
        if len <= 1 {
            return;
        }
        let start = self.nodes[idx].children_start as usize;
        let end = start + len;
        let nodes_ref = &self.nodes;
        let names_ref = &self.names;
        let slice = &mut self.child_order[start..end];
        sort_child_slice(slice, nodes_ref, names_ref, column, descending);
    }

    /// Re-sorts every directory's direct children in-place by `column` and direction.
    pub fn sort_children_by(&mut self, column: SortColumn, descending: bool) {
        let n = self.nodes.len();
        for idx in 0..n {
            let len = self.nodes[idx].children_len as usize;
            if len <= 1 {
                continue;
            }
            let start = self.nodes[idx].children_start as usize;
            let end = start + len;
            let nodes_ref = &self.nodes;
            let names_ref = &self.names;
            let slice = &mut self.child_order[start..end];
            sort_child_slice(slice, nodes_ref, names_ref, column, descending);
        }
    }

    /// Attaches optional `[Free Space]` and `[Unknown / Reserved]` virtual nodes directly
    /// under `root` based on `volume` capacity vs scanned `allocated_size`, then refreshes
    /// the CSR index and sorts `root`'s direct children.
    pub fn attach_volume_space_nodes(
        &mut self,
        volume: &VolumeInfo,
        sort_metric: SizeMetric,
    ) -> Result<()> {
        if self.root.is_none() || self.root.index() >= self.nodes.len() {
            return Ok(());
        }

        let scanned_allocated = self.nodes[self.root.index()].allocated_size;
        let used_bytes = volume.used_bytes();
        let unknown_bytes = used_bytes.saturating_sub(scanned_allocated);
        let free_bytes = volume.free_bytes;

        let mut added = false;

        if unknown_bytes > 0 {
            self.add_node_with_ext(
                NodeInput::file(
                    self.root,
                    UNKNOWN_SPACE_NODE_NAME,
                    unknown_bytes,
                    unknown_bytes,
                    0,
                    NodeFlags::VIRTUAL,
                ),
                ExtId::NONE,
            )?;
            added = true;
        }

        if free_bytes > 0 {
            self.add_node_with_ext(
                NodeInput::file(
                    self.root,
                    FREE_SPACE_NODE_NAME,
                    free_bytes,
                    free_bytes,
                    0,
                    NodeFlags::VIRTUAL,
                ),
                ExtId::NONE,
            )?;
            added = true;
        }

        if added {
            self.rebuild_children_index();
            self.sort_children_by(sort_metric.into(), true);
        }

        Ok(())
    }

    /// Dynamically shows or hides `[Free Space]` and `[Unknown / Reserved]` virtual children
    /// directly under `root` without requiring a rescan.
    ///
    /// Existing virtual space nodes are toggled via [`NodeFlags::DELETED`]; missing nodes are
    /// appended lazily on first enable. Preserves the active `(sort_col, sort_desc)` ordering.
    pub fn sync_volume_space_nodes(
        &mut self,
        volume: &VolumeInfo,
        show_free: bool,
        show_unknown: bool,
        sort_col: SortColumn,
        sort_desc: bool,
    ) -> Result<()> {
        if self.root.is_none() || self.root.index() >= self.nodes.len() {
            return Ok(());
        }

        let scanned_allocated = self.nodes[self.root.index()].allocated_size;
        let unknown_bytes = volume.used_bytes().saturating_sub(scanned_allocated);
        let free_bytes = volume.free_bytes;

        let mut free_node: Option<NodeId> = None;
        let mut unknown_node: Option<NodeId> = None;
        for &cid in self.children(self.root) {
            if self.nodes[cid.index()].is_virtual() {
                let name = self.name(cid);
                if name == FREE_SPACE_NODE_NAME {
                    free_node = Some(cid);
                } else if name == UNKNOWN_SPACE_NODE_NAME {
                    unknown_node = Some(cid);
                }
            }
        }

        let mut added_new = false;

        // Sync [Free Space]
        let want_free = show_free && free_bytes > 0;
        if let Some(id) = free_node {
            let node = &mut self.nodes[id.index()];
            node.logical_size = free_bytes;
            node.allocated_size = free_bytes;
            if want_free {
                node.flags.remove(NodeFlags::DELETED);
            } else {
                node.flags.insert(NodeFlags::DELETED);
            }
        } else if want_free {
            self.add_node_with_ext(
                NodeInput::file(
                    self.root,
                    FREE_SPACE_NODE_NAME,
                    free_bytes,
                    free_bytes,
                    0,
                    NodeFlags::VIRTUAL,
                ),
                ExtId::NONE,
            )?;
            added_new = true;
        }

        // Sync [Unknown / Reserved]
        let want_unknown = show_unknown && unknown_bytes > 0;
        if let Some(id) = unknown_node {
            let node = &mut self.nodes[id.index()];
            node.logical_size = unknown_bytes;
            node.allocated_size = unknown_bytes;
            if want_unknown {
                node.flags.remove(NodeFlags::DELETED);
            } else {
                node.flags.insert(NodeFlags::DELETED);
            }
        } else if want_unknown {
            self.add_node_with_ext(
                NodeInput::file(
                    self.root,
                    UNKNOWN_SPACE_NODE_NAME,
                    unknown_bytes,
                    unknown_bytes,
                    0,
                    NodeFlags::VIRTUAL,
                ),
                ExtId::NONE,
            )?;
            added_new = true;
        }

        if added_new {
            self.rebuild_children_index();
            self.sort_children_by(sort_col, sort_desc);
        } else if free_node.is_some() || unknown_node.is_some() {
            // Re-sort root's direct children slice in O(k log k) so newly shown space nodes sit in place.
            let root_idx = self.root.index();
            let start = self.nodes[root_idx].children_start as usize;
            let len = self.nodes[root_idx].children_len as usize;
            if len > 1 {
                let nodes_ref = &self.nodes;
                let names_ref = &self.names;
                let slice = &mut self.child_order[start..start + len];
                sort_child_slice(slice, nodes_ref, names_ref, sort_col, sort_desc);
            }
        }

        Ok(())
    }

    /// Returns the extra active virtual space bytes (`[Free Space]` + `[Unknown / Reserved]`)
    /// currently visible directly under `root` for accurate root-level percentage bars.
    pub fn active_virtual_space_bytes(&self, metric: SizeMetric) -> u64 {
        if self.root.is_none() || self.root.index() >= self.nodes.len() {
            return 0;
        }
        let mut extra: u64 = 0;
        for &cid in self.children(self.root) {
            let node = &self.nodes[cid.index()];
            if node.is_virtual() && !node.flags.contains(NodeFlags::DELETED) {
                let name = self.name(cid);
                if name == FREE_SPACE_NODE_NAME || name == UNKNOWN_SPACE_NODE_NAME {
                    extra = extra.saturating_add(metric.node_size(node));
                }
            }
        }
        extra
    }
}

fn finalize_ext_stats(
    ext_buckets: Vec<ExtBucket>,
    other_bucket: ExtBucket,
    denom: u64,
    metric: SizeMetric,
) -> Vec<ExtStat> {
    let mut ext_stats: Vec<ExtStat> = Vec::with_capacity(ext_buckets.len());
    for (slot, b) in ext_buckets.into_iter().enumerate() {
        if b.file_count == 0 {
            continue;
        }
        let numerator = match metric {
            SizeMetric::Allocated => b.allocated_size,
            SizeMetric::Logical => b.logical_size,
        };
        let percentage = if denom > 0 {
            (numerator as f64 / denom as f64) * 100.0
        } else {
            0.0
        };
        ext_stats.push(ExtStat {
            ext_id: ExtId(slot as u16),
            logical_size: b.logical_size,
            allocated_size: b.allocated_size,
            file_count: b.file_count,
            percentage,
        });
    }
    if other_bucket.file_count > 0 {
        let numerator = match metric {
            SizeMetric::Allocated => other_bucket.allocated_size,
            SizeMetric::Logical => other_bucket.logical_size,
        };
        let percentage = if denom > 0 {
            (numerator as f64 / denom as f64) * 100.0
        } else {
            0.0
        };
        ext_stats.push(ExtStat {
            ext_id: ExtId::OTHER,
            logical_size: other_bucket.logical_size,
            allocated_size: other_bucket.allocated_size,
            file_count: other_bucket.file_count,
            percentage,
        });
    }

    ext_stats.sort_unstable_by(|a, b| {
        let primary = match metric {
            SizeMetric::Allocated => b.allocated_size.cmp(&a.allocated_size),
            SizeMetric::Logical => b.logical_size.cmp(&a.logical_size),
        };
        primary
            .then_with(|| b.file_count.cmp(&a.file_count))
            .then_with(|| a.ext_id.cmp(&b.ext_id))
    });

    ext_stats
}

#[inline]
fn apply_signed_delta_u64(base: u64, delta: i128) -> u64 {
    if delta >= 0 {
        base.saturating_add(delta.min(i128::from(u64::MAX)) as u64)
    } else {
        base.saturating_sub(delta.unsigned_abs().min(u128::from(u64::MAX)) as u64)
    }
}

#[inline]
fn apply_signed_delta_u32(base: u32, delta: i64) -> u32 {
    if delta >= 0 {
        base.saturating_add(delta.min(i64::from(u32::MAX)) as u32)
    } else {
        base.saturating_sub(delta.unsigned_abs().min(u64::from(u32::MAX)) as u32)
    }
}

fn sort_child_slice(
    slice: &mut [NodeId],
    nodes: &[Node],
    names: &crate::string_arena::StringArena,
    column: SortColumn,
    descending: bool,
) {
    slice.sort_unstable_by(|&a_id, &b_id| {
        let a = &nodes[a_id.index()];
        let b = &nodes[b_id.index()];

        let ord = match column {
            SortColumn::AllocatedSize => a
                .allocated_size
                .cmp(&b.allocated_size)
                .then_with(|| a.logical_size.cmp(&b.logical_size)),
            SortColumn::LogicalSize => a
                .logical_size
                .cmp(&b.logical_size)
                .then_with(|| a.allocated_size.cmp(&b.allocated_size)),
            SortColumn::ItemCount => {
                let a_items = a.file_count as u64 + a.dir_count as u64;
                let b_items = b.file_count as u64 + b.dir_count as u64;
                a_items.cmp(&b_items)
            }
            SortColumn::Mtime => a.mtime.cmp(&b.mtime),
            SortColumn::Name => {
                let a_name = names.get_raw(a.name_offset, a.name_len);
                let b_name = names.get_raw(b.name_offset, b.name_len);
                cmp_ascii_case_insensitive(a_name, b_name)
            }
        };

        let directed = if descending { ord.reverse() } else { ord };
        directed
            .then_with(|| b.is_dir().cmp(&a.is_dir()))
            .then_with(|| a_id.cmp(&b_id))
    });
}

#[inline]
fn cmp_ascii_case_insensitive(a: &str, b: &str) -> Ordering {
    for (ba, bb) in a.bytes().zip(b.bytes()) {
        let ca = ba.to_ascii_lowercase();
        let cb = bb.to_ascii_lowercase();
        if ca != cb {
            return ca.cmp(&cb);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::{DriveKind, FileSystemType, MftEligibility};
    use std::path::PathBuf;

    #[test]
    fn aggregates_bottom_up_sorts_children_and_deduplicates_hardlinks() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let dir_a = arena
            .add_node(NodeInput::dir(root, "Alpha", 10, NodeFlags::empty()))
            .unwrap();
        let dir_b = arena
            .add_node(NodeInput::dir(root, "Beta", 20, NodeFlags::empty()))
            .unwrap();

        let small = arena
            .add_node(NodeInput::file(
                dir_a,
                "notes.txt",
                100,
                4096,
                100,
                NodeFlags::empty(),
            ))
            .unwrap();
        let large = arena
            .add_node(NodeInput::file(
                dir_b,
                "video.MP4",
                50_000,
                53_248,
                200,
                NodeFlags::empty(),
            ))
            .unwrap();
        // Hard link duplicate of video.MP4 inside Alpha: preserves logical size for UI,
        // allocated_size = 0, and must NOT be double counted in totals or ext stats.
        let hardlink_dup = arena
            .add_node(NodeInput::file(
                dir_a,
                "video_link.mp4",
                50_000,
                0,
                200,
                NodeFlags::HARD_LINK_DUP,
            ))
            .unwrap();

        let summary = arena.aggregate(SizeMetric::Allocated);

        // Root totals exclude hardlink_dup from both logical and allocated sizes.
        assert_eq!(summary.total_logical_bytes, 50_100);
        assert_eq!(summary.total_allocated_bytes, 57_344);
        assert_eq!(summary.total_files, 3);
        assert_eq!(summary.total_dirs, 2);
        assert_eq!(summary.hard_link_duplicates, 1);

        // Hardlink leaf itself still preserves its logical size for display.
        assert_eq!(arena[hardlink_dup].logical_size, 50_000);
        assert_eq!(arena[hardlink_dup].allocated_size, 0);

        // Children of root sorted descending by allocated size: Beta (53248) before Alpha (4096).
        assert_eq!(arena.children(root), &[dir_b, dir_a]);
        assert_eq!(arena.children(dir_a), &[small, hardlink_dup]);
        assert_eq!(arena.children(dir_b), &[large]);

        // Extension breakdown: mp4 first, then txt; mp4 file_count is 1 (dup excluded).
        assert_eq!(summary.ext_stats.len(), 2);
        assert_eq!(
            arena.extensions().resolve(summary.ext_stats[0].ext_id),
            Some("mp4")
        );
        assert_eq!(summary.ext_stats[0].file_count, 1);
        assert_eq!(summary.ext_stats[0].allocated_size, 53_248);
        assert_eq!(
            arena.extensions().resolve(summary.ext_stats[1].ext_id),
            Some("txt")
        );
        assert_eq!(summary.ext_stats[1].file_count, 1);
    }

    #[test]
    fn attaches_free_and_unknown_space_virtual_nodes() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let file = arena
            .add_node(NodeInput::file(
                root,
                "data.bin",
                1000,
                4096,
                0,
                NodeFlags::empty(),
            ))
            .unwrap();

        let _ = arena.aggregate(SizeMetric::Allocated);

        let vol = VolumeInfo {
            mount_point: PathBuf::from("C:\\"),
            mount_points: vec![PathBuf::from("C:\\")],
            volume_id: None,
            device_path: Some(r"\\.\C:".into()),
            label: "OS".into(),
            fs_type: FileSystemType::Ntfs,
            drive_kind: DriveKind::Fixed,
            total_bytes: 100_000,
            free_bytes: 60_000,
            available_bytes: 60_000,
            cluster_size: 4096,
            mft_eligibility: MftEligibility::Eligible,
        };

        arena
            .attach_volume_space_nodes(&vol, SizeMetric::Allocated)
            .unwrap();

        let children = arena.children(root);
        assert_eq!(children.len(), 3);
        // Sorted descending: [Free Space] (60000), [Unknown / Reserved] (40000 - 4096 = 35904), data.bin (4096)
        assert_eq!(arena.name(children[0]), FREE_SPACE_NODE_NAME);
        assert_eq!(arena[children[0]].allocated_size, 60_000);
        assert!(arena[children[0]].is_virtual());

        assert_eq!(arena.name(children[1]), UNKNOWN_SPACE_NODE_NAME);
        assert_eq!(arena[children[1]].allocated_size, 35_904);
        assert!(arena[children[1]].is_virtual());

        assert_eq!(children[2], file);
    }

    #[test]
    fn toggles_volume_space_nodes_idempotently() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let _file = arena
            .add_node(NodeInput::file(root, "a.bin", 1000, 4096, 0, NodeFlags::empty()))
            .unwrap();
        let _ = arena.aggregate(SizeMetric::Allocated);

        let vol = VolumeInfo {
            mount_point: PathBuf::from("C:\\"),
            mount_points: vec![PathBuf::from("C:\\")],
            volume_id: None,
            device_path: Some(r"\\.\C:".into()),
            label: "OS".into(),
            fs_type: FileSystemType::Ntfs,
            drive_kind: DriveKind::Fixed,
            total_bytes: 100_000,
            free_bytes: 60_000,
            available_bytes: 60_000,
            cluster_size: 4096,
            mft_eligibility: MftEligibility::Eligible,
        };

        // Enable only Free Space
        arena
            .sync_volume_space_nodes(&vol, true, false, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(arena.active_virtual_space_bytes(SizeMetric::Allocated), 60_000);

        // Enable both
        arena
            .sync_volume_space_nodes(&vol, true, true, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(
            arena.active_virtual_space_bytes(SizeMetric::Allocated),
            60_000 + 35_904
        );

        // Disable Free Space, keep Unknown
        arena
            .sync_volume_space_nodes(&vol, false, true, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(arena.active_virtual_space_bytes(SizeMetric::Allocated), 35_904);

        // Disable both
        arena
            .sync_volume_space_nodes(&vol, false, false, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(arena.active_virtual_space_bytes(SizeMetric::Allocated), 0);

        // Re-enable both without duplicating nodes
        let len_before = arena.len();
        arena
            .sync_volume_space_nodes(&vol, true, true, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(arena.len(), len_before);
        assert_eq!(
            arena.active_virtual_space_bytes(SizeMetric::Allocated),
            60_000 + 35_904
        );
    }

    #[test]
    fn marks_deleted_and_propagates_deltas_without_double_counting() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let big_dir = arena
            .add_node(NodeInput::dir(root, "Big", 0, NodeFlags::empty()))
            .unwrap();
        let small_dir = arena
            .add_node(NodeInput::dir(root, "Small", 0, NodeFlags::empty()))
            .unwrap();
        let f1 = arena
            .add_node(NodeInput::file(big_dir, "a.mp4", 9_000, 12_288, 0, NodeFlags::empty()))
            .unwrap();
        let f2 = arena
            .add_node(NodeInput::file(big_dir, "b.txt", 1_000, 4_096, 0, NodeFlags::empty()))
            .unwrap();
        let _f3 = arena
            .add_node(NodeInput::file(small_dir, "c.bin", 5_000, 8_192, 0, NodeFlags::empty()))
            .unwrap();
        let _ = arena.aggregate(SizeMetric::Allocated);

        // Before deletion: Big (16384) > Small (8192)
        assert_eq!(arena.children(root), &[big_dir, small_dir]);

        // Delete a.mp4: Big drops to 4096, so root children re-sort to [Small, Big]!
        let delta = arena.mark_deleted_and_propagate(&[f1], SortColumn::AllocatedSize, true);
        assert_eq!(delta.delta_logical, -9_000);
        assert_eq!(delta.delta_allocated, -12_288);
        assert_eq!(delta.delta_files, -1);
        assert_eq!(delta.delta_dirs, 0);
        assert_eq!(delta.deleted_nodes, 1);
        assert_eq!(arena[big_dir].allocated_size, 4_096);
        assert_eq!(arena[root].allocated_size, 12_288);
        assert_eq!(arena.children(root), &[small_dir, big_dir]);
        assert_eq!(arena.children(big_dir), &[f2]);

        // Passing both `big_dir` and its child `f2` must normalize to only `big_dir` (no double subtraction).
        let delta2 =
            arena.mark_deleted_and_propagate(&[big_dir, f2], SortColumn::AllocatedSize, true);
        assert_eq!(delta2.delta_allocated, -4_096);
        assert_eq!(delta2.delta_files, -1);
        assert_eq!(delta2.delta_dirs, -1);
        assert_eq!(delta2.deleted_nodes, 2);
        assert_eq!(arena[root].allocated_size, 8_192);
        assert_eq!(arena[root].file_count, 1);
        assert_eq!(arena[root].dir_count, 1);
        assert_eq!(arena.children(root), &[small_dir]);

        let ext_stats = arena.recompute_ext_stats(SizeMetric::Allocated);
        assert_eq!(ext_stats.len(), 1);
        assert_eq!(arena.extensions().resolve(ext_stats[0].ext_id), Some("bin"));
        assert!((ext_stats[0].percentage - 100.0).abs() < 1e-6);
    }

    #[test]
    fn splices_rescanned_subtree_and_updates_ancestors_and_sort_order() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let dir_a = arena
            .add_node(NodeInput::dir(root, "Alpha", 0, NodeFlags::empty()))
            .unwrap();
        let dir_b = arena
            .add_node(NodeInput::dir(root, "Beta", 0, NodeFlags::empty()))
            .unwrap();
        let old_file = arena
            .add_node(NodeInput::file(dir_a, "old.log", 2_000, 4_096, 10, NodeFlags::empty()))
            .unwrap();
        let _b_file = arena
            .add_node(NodeInput::file(dir_b, "keep.iso", 8_000, 8_192, 10, NodeFlags::empty()))
            .unwrap();
        let _ = arena.aggregate(SizeMetric::Allocated);
        assert_eq!(arena.children(root), &[dir_b, dir_a]);

        // Fresh scan of Alpha now contains a 20 KiB archive and a subdirectory with 1 file.
        let mut fresh = TreeArena::new();
        let f_root = fresh.add_root("C:\\Alpha", 50, NodeFlags::empty()).unwrap();
        let f_sub = fresh
            .add_node(NodeInput::dir(f_root, "Sub", 50, NodeFlags::empty()))
            .unwrap();
        let _ = fresh
            .add_node(NodeInput::file(f_sub, "new.zip", 20_000, 20_480, 50, NodeFlags::empty()))
            .unwrap();
        let _ = fresh.aggregate(SizeMetric::Allocated);

        let delta = arena
            .splice_rescanned_subtree(dir_a, &fresh, SortColumn::AllocatedSize, true)
            .unwrap();
        assert_eq!(delta.delta_logical, 18_000);
        assert_eq!(delta.delta_allocated, 16_384);
        assert_eq!(delta.delta_files, 0);
        assert_eq!(delta.delta_dirs, 1);
        assert_eq!(delta.deleted_nodes, 1);
        assert_eq!(delta.inserted_nodes, 2);
        assert!(arena[old_file].flags.contains(NodeFlags::DELETED));

        // Alpha grew to 20480, surpassing Beta (8192) -> root re-sorted to [dir_a, dir_b].
        assert_eq!(arena[dir_a].allocated_size, 20_480);
        assert_eq!(arena[root].allocated_size, 28_672);
        assert_eq!(arena[root].file_count, 2);
        assert_eq!(arena[root].dir_count, 3);
        assert_eq!(arena.children(root), &[dir_a, dir_b]);

        // Recomputed path of spliced grandchild is intact!
        let spliced_sub = arena.children(dir_a)[0];
        let spliced_zip = arena.children(spliced_sub)[0];
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            arena.full_path_string(spliced_zip),
            format!("C:\\Alpha{sep}Sub{sep}new.zip")
        );

        let ext_stats = arena.recompute_ext_stats(SizeMetric::Allocated);
        assert_eq!(ext_stats.len(), 2);
        assert_eq!(arena.extensions().resolve(ext_stats[0].ext_id), Some("zip"));
        assert_eq!(arena.extensions().resolve(ext_stats[1].ext_id), Some("iso"));
    }
}
