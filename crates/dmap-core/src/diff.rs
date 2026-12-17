//! Snapshot Diff engine: compares two [`TreeArena`] snapshots (e.g. taken on different dates)
//! and reports per-directory / per-file growth and shrinkage (`+GB / -GB`).

use std::cmp::Ordering;
use std::io::Write;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::aggregate::SizeMetric;
use crate::arena::TreeArena;
use crate::error::{DmapError, Result};
use crate::export::write_csv_field;
use crate::node::{NodeFlags, NodeId};

/// Classification of how a directory or file changed between two snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiffStatus {
    Added,
    Removed,
    Grown,
    Shrunk,
    Unchanged,
}

impl DiffStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Grown => "Grown",
            Self::Shrunk => "Shrunk",
            Self::Unchanged => "Unchanged",
        }
    }

    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Added => "Eklendi",
            Self::Removed => "Silindi",
            Self::Grown => "Büyüdü",
            Self::Shrunk => "Küçüldü",
            Self::Unchanged => "Değişmedi",
        }
    }
}

/// Sort criterion for [`SnapshotDiff::sort_by`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DiffSortColumn {
    #[default]
    AbsDelta,
    SignedDelta,
    AfterSize,
    BeforeSize,
    Path,
}

/// Configuration for [`compute_snapshot_diff`].
#[derive(Debug, Clone)]
pub struct DiffOptions {
    /// Primary size metric used for growth/shrink status and default sorting.
    pub metric: SizeMetric,
    /// Whether to include individual files in addition to directories (default: `false` = dirs only).
    pub include_files: bool,
    /// Minimum absolute byte change (`|delta|`) required to keep an entry (default: `1`).
    pub min_abs_delta_bytes: u64,
    /// Optional maximum directory depth relative to root (`None` = unlimited).
    pub max_depth: Option<usize>,
    /// Include entries with `delta == 0` (default: `false`).
    pub include_unchanged: bool,
    /// Whether path matching is case-insensitive (defaults to `true` on Windows-style `\` trees).
    pub case_insensitive: Option<bool>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            metric: SizeMetric::Allocated,
            include_files: false,
            min_abs_delta_bytes: 1,
            max_depth: None,
            include_unchanged: false,
            case_insensitive: None,
        }
    }
}

/// Single directory or file delta between `before` and `after` snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffEntry {
    pub relative_path: String,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub before_allocated: u64,
    pub after_allocated: u64,
    pub delta_allocated: i64,
    pub before_logical: u64,
    pub after_logical: u64,
    pub delta_logical: i64,
    pub before_files: u64,
    pub after_files: u64,
    pub delta_files: i64,
    pub status: DiffStatus,
}

impl DiffEntry {
    #[inline]
    pub const fn delta_for(&self, metric: SizeMetric) -> i64 {
        match metric {
            SizeMetric::Allocated => self.delta_allocated,
            SizeMetric::Logical => self.delta_logical,
        }
    }

    #[inline]
    pub const fn before_for(&self, metric: SizeMetric) -> u64 {
        match metric {
            SizeMetric::Allocated => self.before_allocated,
            SizeMetric::Logical => self.before_logical,
        }
    }

    #[inline]
    pub const fn after_for(&self, metric: SizeMetric) -> u64 {
        match metric {
            SizeMetric::Allocated => self.after_allocated,
            SizeMetric::Logical => self.after_logical,
        }
    }
}

/// Complete diff result between two snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub before_root: String,
    pub after_root: String,
    pub before_allocated: u64,
    pub after_allocated: u64,
    pub net_delta_allocated: i64,
    pub before_logical: u64,
    pub after_logical: u64,
    pub net_delta_logical: i64,
    pub before_files: u64,
    pub after_files: u64,
    pub net_delta_files: i64,
    pub before_dirs: u64,
    pub after_dirs: u64,
    pub net_delta_dirs: i64,
    pub grown_count: usize,
    pub shrunk_count: usize,
    pub added_count: usize,
    pub removed_count: usize,
    pub entries: Vec<DiffEntry>,
}

impl SnapshotDiff {
    /// Re-sorts `entries` in place by the requested column and direction.
    pub fn sort_by(&mut self, col: DiffSortColumn, metric: SizeMetric, descending: bool) {
        self.entries.sort_unstable_by(|a, b| {
            let ord = match col {
                DiffSortColumn::AbsDelta => a
                    .delta_for(metric)
                    .unsigned_abs()
                    .cmp(&b.delta_for(metric).unsigned_abs()),
                DiffSortColumn::SignedDelta => a.delta_for(metric).cmp(&b.delta_for(metric)),
                DiffSortColumn::AfterSize => a.after_for(metric).cmp(&b.after_for(metric)),
                DiffSortColumn::BeforeSize => a.before_for(metric).cmp(&b.before_for(metric)),
                DiffSortColumn::Path => a
                    .relative_path
                    .to_ascii_lowercase()
                    .cmp(&b.relative_path.to_ascii_lowercase()),
            };
            let primary = if descending { ord.reverse() } else { ord };
            if primary != Ordering::Equal {
                primary
            } else {
                a.relative_path.cmp(&b.relative_path)
            }
        });
    }
}

/// Computes a hierarchical diff between `before` and `after` [`TreeArena`] snapshots.
///
/// Matches directories level-by-level by relative path name without building global full-path
/// hash maps for every single file, keeping comparison fast even on million-node trees.
pub fn compute_snapshot_diff(
    before: &TreeArena,
    after: &TreeArena,
    opts: &DiffOptions,
) -> SnapshotDiff {
    let sep = after.path_separator();
    let case_insensitive = opts
        .case_insensitive
        .unwrap_or(before.path_separator() == '\\' || after.path_separator() == '\\');

    let (b_root, b_name, b_alloc, b_log, b_files, b_dirs) = root_summary(before);
    let (a_root, a_name, a_alloc, a_log, a_files, a_dirs) = root_summary(after);

    let mut diff = SnapshotDiff {
        before_root: b_name,
        after_root: a_name,
        before_allocated: b_alloc,
        after_allocated: a_alloc,
        net_delta_allocated: signed_diff(a_alloc, b_alloc),
        before_logical: b_log,
        after_logical: a_log,
        net_delta_logical: signed_diff(a_log, b_log),
        before_files: b_files,
        after_files: a_files,
        net_delta_files: signed_diff(a_files, b_files),
        before_dirs: b_dirs,
        after_dirs: a_dirs,
        net_delta_dirs: signed_diff(a_dirs, b_dirs),
        grown_count: 0,
        shrunk_count: 0,
        added_count: 0,
        removed_count: 0,
        entries: Vec::new(),
    };

    if b_root.is_none() && a_root.is_none() {
        return diff;
    }

    // Iterative worklist of paired `(before_dir, after_dir, relative_prefix, depth)`.
    let mut stack: Vec<(Option<NodeId>, Option<NodeId>, String, usize)> =
        vec![(b_root.is_some().then_some(b_root), a_root.is_some().then_some(a_root), String::new(), 0)];

    while let Some((b_dir, a_dir, prefix, depth)) = stack.pop() {
        if let Some(max_d) = opts.max_depth
            && depth >= max_d
        {
            continue;
        }
        let child_depth = depth + 1;

        let mut b_map: FxHashMap<String, NodeId> = FxHashMap::default();
        if let Some(bd) = b_dir {
            for &cid in before.children(bd) {
                let n = &before[cid];
                if n.flags.contains(NodeFlags::DELETED) || n.is_virtual() {
                    continue;
                }
                if !n.is_dir() && !opts.include_files {
                    continue;
                }
                let key = make_key(before.name(cid), n.is_dir(), case_insensitive);
                b_map.entry(key).or_insert(cid);
            }
        }

        let mut a_map: FxHashMap<String, NodeId> = FxHashMap::default();
        if let Some(ad) = a_dir {
            for &cid in after.children(ad) {
                let n = &after[cid];
                if n.flags.contains(NodeFlags::DELETED) || n.is_virtual() {
                    continue;
                }
                if !n.is_dir() && !opts.include_files {
                    continue;
                }
                let key = make_key(after.name(cid), n.is_dir(), case_insensitive);
                a_map.entry(key).or_insert(cid);
            }
        }

        // Visit all items present in `after` (matched or added).
        for (key, a_id) in &a_map {
            let b_id = b_map.remove(key);
            let a_node = &after[*a_id];
            let name = after.name(*a_id);
            let rel_path = join_rel(&prefix, name, sep);

            let (ba, bl, bf) = b_id
                .map(|id| {
                    let n = &before[id];
                    (n.allocated_size, n.logical_size, u64::from(n.file_count))
                })
                .unwrap_or((0, 0, 0));
            let aa = a_node.allocated_size;
            let al = a_node.logical_size;
            let af = u64::from(a_node.file_count);

            let da = signed_diff(aa, ba);
            let dl = signed_diff(al, bl);
            let df = signed_diff(af, bf);

            let metric_delta = match opts.metric {
                SizeMetric::Allocated => da,
                SizeMetric::Logical => dl,
            };

            let status = if b_id.is_none() {
                DiffStatus::Added
            } else if metric_delta > 0 {
                DiffStatus::Grown
            } else if metric_delta < 0 {
                DiffStatus::Shrunk
            } else {
                DiffStatus::Unchanged
            };

            let keep = if status == DiffStatus::Unchanged {
                opts.include_unchanged && opts.min_abs_delta_bytes == 0
            } else {
                metric_delta.unsigned_abs() >= opts.min_abs_delta_bytes
                    || (status == DiffStatus::Added && opts.min_abs_delta_bytes == 0)
            };

            if keep {
                record_status_count(&mut diff, status);
                diff.entries.push(DiffEntry {
                    relative_path: rel_path.clone(),
                    name: name.to_string(),
                    is_dir: a_node.is_dir(),
                    depth: child_depth,
                    before_allocated: ba,
                    after_allocated: aa,
                    delta_allocated: da,
                    before_logical: bl,
                    after_logical: al,
                    delta_logical: dl,
                    before_files: bf,
                    after_files: af,
                    delta_files: df,
                    status,
                });
            }

            // Recurse into directories that exist in BOTH snapshots (added subtrees are already
            // summarized cleanly at their top-level added directory unless user explicitly drills).
            if a_node.is_dir() && b_id.is_some() {
                stack.push((b_id, Some(*a_id), rel_path, child_depth));
            }
        }

        // Remaining items in `b_map` were completely removed.
        for (_key, b_id) in b_map {
            let b_node = &before[b_id];
            let name = before.name(b_id);
            let rel_path = join_rel(&prefix, name, sep);

            let ba = b_node.allocated_size;
            let bl = b_node.logical_size;
            let bf = u64::from(b_node.file_count);
            let da = signed_diff(0, ba);
            let dl = signed_diff(0, bl);
            let df = signed_diff(0, bf);

            let metric_delta = match opts.metric {
                SizeMetric::Allocated => da,
                SizeMetric::Logical => dl,
            };

            if metric_delta.unsigned_abs() >= opts.min_abs_delta_bytes
                || opts.min_abs_delta_bytes == 0
            {
                record_status_count(&mut diff, DiffStatus::Removed);
                diff.entries.push(DiffEntry {
                    relative_path: rel_path,
                    name: name.to_string(),
                    is_dir: b_node.is_dir(),
                    depth: child_depth,
                    before_allocated: ba,
                    after_allocated: 0,
                    delta_allocated: da,
                    before_logical: bl,
                    after_logical: 0,
                    delta_logical: dl,
                    before_files: bf,
                    after_files: 0,
                    delta_files: df,
                    status: DiffStatus::Removed,
                });
            }
        }
    }

    diff.sort_by(DiffSortColumn::AbsDelta, opts.metric, true);
    diff
}

/// Exports a [`SnapshotDiff`] table as RFC 4180 CSV.
pub fn export_diff_csv<W: Write>(diff: &SnapshotDiff, mut writer: W) -> Result<usize> {
    writeln!(
        writer,
        "RelativePath,Type,Status,Depth,BeforeAllocated,AfterAllocated,DeltaAllocated,BeforeLogical,AfterLogical,DeltaLogical,BeforeFiles,AfterFiles,DeltaFiles"
    )
    .map_err(|e| DmapError::Export(e.to_string()))?;

    for entry in &diff.entries {
        write_csv_field(&mut writer, &entry.relative_path)?;
        let kind = if entry.is_dir { "dir" } else { "file" };
        writeln!(
            writer,
            ",{kind},{},{},{},{},{},{},{},{},{},{},{}",
            entry.status.as_str(),
            entry.depth,
            entry.before_allocated,
            entry.after_allocated,
            entry.delta_allocated,
            entry.before_logical,
            entry.after_logical,
            entry.delta_logical,
            entry.before_files,
            entry.after_files,
            entry.delta_files,
        )
        .map_err(|e| DmapError::Export(e.to_string()))?;
    }
    writer.flush().map_err(|e| DmapError::Export(e.to_string()))?;
    Ok(diff.entries.len())
}

/// Exports a [`SnapshotDiff`] as pretty-printed JSON.
pub fn export_diff_json<W: Write>(diff: &SnapshotDiff, mut writer: W) -> Result<()> {
    serde_json::to_writer_pretty(&mut writer, diff)
        .map_err(|e| DmapError::Export(e.to_string()))?;
    writer
        .write_all(b"\n")
        .map_err(|e| DmapError::Export(e.to_string()))?;
    writer.flush().map_err(|e| DmapError::Export(e.to_string()))?;
    Ok(())
}

fn root_summary(arena: &TreeArena) -> (NodeId, String, u64, u64, u64, u64) {
    let root = arena.root();
    if root.is_none() || root.index() >= arena.len() {
        return (NodeId::NONE, String::new(), 0, 0, 0, 0);
    }
    let n = &arena[root];
    let virtual_alloc = arena.active_virtual_space_bytes(SizeMetric::Allocated);
    let virtual_log = arena.active_virtual_space_bytes(SizeMetric::Logical);
    (
        root,
        arena.name(root).to_string(),
        n.allocated_size.saturating_sub(virtual_alloc),
        n.logical_size.saturating_sub(virtual_log),
        u64::from(n.file_count),
        u64::from(n.dir_count),
    )
}

fn make_key(name: &str, is_dir: bool, case_insensitive: bool) -> String {
    let prefix = if is_dir { 'D' } else { 'F' };
    let mut out = String::with_capacity(name.len() + 2);
    out.push(prefix);
    out.push('\0');
    if case_insensitive {
        for ch in name.chars() {
            out.push(ch.to_ascii_lowercase());
        }
    } else {
        out.push_str(name);
    }
    out
}

fn join_rel(prefix: &str, name: &str, sep: char) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}{sep}{name}")
    }
}

#[inline]
fn signed_diff(after: u64, before: u64) -> i64 {
    if after >= before {
        (after - before).min(i64::MAX as u64) as i64
    } else {
        -((before - after).min(i64::MAX as u64) as i64)
    }
}

fn record_status_count(diff: &mut SnapshotDiff, status: DiffStatus) {
    match status {
        DiffStatus::Added => diff.added_count += 1,
        DiffStatus::Removed => diff.removed_count += 1,
        DiffStatus::Grown => diff.grown_count += 1,
        DiffStatus::Shrunk => diff.shrunk_count += 1,
        DiffStatus::Unchanged => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeInput;

    fn build_snapshot(videos_size: u64, include_old: bool, include_new: bool) -> TreeArena {
        let mut arena = TreeArena::new();
        arena.set_path_separator('\\');
        let root = arena.add_root("C:\\", 0, NodeFlags::DIRECTORY).unwrap();
        let media = arena
            .add_node(NodeInput::dir(root, "Media", 0, NodeFlags::DIRECTORY))
            .unwrap();
        arena
            .add_node(NodeInput::file(media, "clip.mp4", videos_size, videos_size, 0, NodeFlags::empty()))
            .unwrap();
        if include_old {
            let old = arena
                .add_node(NodeInput::dir(root, "OldLogs", 0, NodeFlags::DIRECTORY))
                .unwrap();
            arena
                .add_node(NodeInput::file(old, "a.log", 20_000, 20_000, 0, NodeFlags::empty()))
                .unwrap();
        }
        if include_new {
            let cache = arena
                .add_node(NodeInput::dir(root, "NewCache", 0, NodeFlags::DIRECTORY))
                .unwrap();
            arena
                .add_node(NodeInput::file(cache, "c.bin", 50_000, 50_000, 0, NodeFlags::empty()))
                .unwrap();
        }
        arena.rebuild_children_index();
        arena.aggregate(SizeMetric::Allocated);
        arena
    }

    #[test]
    fn detects_grown_removed_and_added_directories() {
        let before = build_snapshot(100_000, true, false);
        let after = build_snapshot(250_000, false, true);

        let diff = compute_snapshot_diff(&before, &after, &DiffOptions::default());
        assert_eq!(diff.before_allocated, 120_000);
        assert_eq!(diff.after_allocated, 300_000);
        assert_eq!(diff.net_delta_allocated, 180_000);
        assert_eq!(diff.grown_count, 1);
        assert_eq!(diff.added_count, 1);
        assert_eq!(diff.removed_count, 1);

        // Top entry by |delta| should be Media (+150,000).
        assert_eq!(diff.entries[0].relative_path, "Media");
        assert_eq!(diff.entries[0].delta_allocated, 150_000);
        assert_eq!(diff.entries[0].status, DiffStatus::Grown);

        // Next should be NewCache (+50,000), then OldLogs (-20,000).
        assert_eq!(diff.entries[1].relative_path, "NewCache");
        assert_eq!(diff.entries[1].status, DiffStatus::Added);
        assert_eq!(diff.entries[2].relative_path, "OldLogs");
        assert_eq!(diff.entries[2].status, DiffStatus::Removed);
        assert_eq!(diff.entries[2].delta_allocated, -20_000);
    }
}
