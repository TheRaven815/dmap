//! Dense `Vec<u32>` NTFS MFT tree builder: merges `$ATTRIBUTE_LIST` extension records,
//! resolves two-pass `FRN -> NodeId` links without hash-map overhead, handles hard links,
//! groups NTFS system metadata / orphans optionally, and supports fast subtree extraction.

use std::collections::{HashMap, HashSet, VecDeque};

use dmap_core::{NodeFlags, NodeId, NodeInput, Result, TreeArena};

use crate::mft::parser::{
    FIRST_USER_FRN, ParsedMftRecord, ROOT_DIR_FRN, resolve_file_names,
};

/// Container name for NTFS metadata (`$MFT`, `$LogFile`, `$Bitmap`, etc.) and orphan records.
pub const NTFS_METADATA_DIR_NAME: &str = "[System / NTFS Metadata]";

/// Hard upper bound on dense FRN lookup table entries (16M records = 64 MiB `Vec<u32>`).
const MAX_DENSE_FRN_TABLE: usize = 16_777_216;

/// Configuration for building a [`TreeArena`] from parsed MFT records.
#[derive(Debug, Clone)]
pub struct MftTreeBuildConfig {
    pub root_name: String,
    pub include_ntfs_metadata: bool,
    pub path_separator: char,
}

/// Statistics produced alongside the constructed [`TreeArena`].
#[derive(Debug, Clone, Copy, Default)]
pub struct MftBuildStats {
    pub base_records: u64,
    pub extension_records_merged: u64,
    pub hard_link_entries: u64,
    pub orphan_entries: u64,
}

/// `(duplicate_node_id, primary_node_id)` mapping emitted for secondary hard links.
pub type HardLinkPairs = Vec<(NodeId, NodeId)>;

/// Merges base and extension MFT records and constructs a flat [`TreeArena`] using dense
/// `FRN -> NodeId` arrays (zero hash maps in the hot path).
pub fn build_tree_from_mft_records(
    worker_batches: Vec<Vec<ParsedMftRecord>>,
    mft_total_records_hint: u64,
    config: &MftTreeBuildConfig,
) -> Result<(TreeArena, MftBuildStats)> {
    let (arena, stats, _links) =
        build_tree_from_mft_records_inner(worker_batches, mft_total_records_hint, config, false)?;
    Ok((arena, stats))
}

/// Same as [`build_tree_from_mft_records`], additionally returning `(dup_node_id, primary_node_id)`
/// pairs for every secondary hard link so [`extract_subtree_with_hardlinks`] can promote links
/// whose primary resides outside an extracted subfolder.
pub fn build_tree_from_mft_records_with_links(
    worker_batches: Vec<Vec<ParsedMftRecord>>,
    mft_total_records_hint: u64,
    config: &MftTreeBuildConfig,
) -> Result<(TreeArena, MftBuildStats, HardLinkPairs)> {
    build_tree_from_mft_records_inner(worker_batches, mft_total_records_hint, config, true)
}

fn build_tree_from_mft_records_inner(
    worker_batches: Vec<Vec<ParsedMftRecord>>,
    mft_total_records_hint: u64,
    config: &MftTreeBuildConfig,
    record_hardlink_pairs: bool,
) -> Result<(TreeArena, MftBuildStats, HardLinkPairs)> {
    let mut total_parsed = 0usize;
    let mut max_frn: u64 = ROOT_DIR_FRN;

    for batch in &worker_batches {
        total_parsed += batch.len();
        for rec in batch {
            let candidate = if rec.base_frn == 0 {
                rec.frn
            } else {
                rec.base_frn
            };
            if candidate < MAX_DENSE_FRN_TABLE as u64 && candidate > max_frn {
                max_frn = candidate;
            }
        }
    }

    let table_len = ((max_frn as usize) + 1)
        .max((mft_total_records_hint as usize).min(MAX_DENSE_FRN_TABLE))
        .min(MAX_DENSE_FRN_TABLE);

    // Phase 1: Partition into base records and extension records, and index base records densely.
    let mut base_records: Vec<ParsedMftRecord> = Vec::with_capacity(total_parsed);
    let mut extension_records: Vec<ParsedMftRecord> = Vec::new();
    let mut frn_to_base_idx: Vec<u32> = vec![u32::MAX; table_len];

    for batch in worker_batches {
        for rec in batch {
            if rec.base_frn == 0 {
                let frn_idx = rec.frn as usize;
                if frn_idx < frn_to_base_idx.len() {
                    let slot = base_records.len() as u32;
                    frn_to_base_idx[frn_idx] = slot;
                    base_records.push(rec);
                }
            } else {
                extension_records.push(rec);
            }
        }
    }

    // Phase 2: Merge all extension records ($ATTRIBUTE_LIST targets) into their base records.
    let mut stats = MftBuildStats {
        base_records: base_records.len() as u64,
        ..MftBuildStats::default()
    };

    for ext in extension_records {
        let target_idx = ext.base_frn as usize;
        if target_idx < frn_to_base_idx.len() {
            let base_slot = frn_to_base_idx[target_idx];
            if base_slot != u32::MAX {
                let base = &mut base_records[base_slot as usize];
                base.logical_size = base.logical_size.saturating_add(ext.logical_size);
                base.allocated_size = base.allocated_size.saturating_add(ext.allocated_size);
                base.has_total_compressed_size |= ext.has_total_compressed_size;
                base.continuation_sparse_allocated = base
                    .continuation_sparse_allocated
                    .saturating_add(ext.continuation_sparse_allocated);
                base.flags |= ext.flags;
                if !base.has_std_info_mtime && ext.has_std_info_mtime {
                    base.mtime = ext.mtime;
                    base.has_std_info_mtime = true;
                } else if base.mtime == 0 && ext.mtime != 0 {
                    base.mtime = ext.mtime;
                }
                if base.reparse_tag.is_none() {
                    base.reparse_tag = ext.reparse_tag;
                }
                base.names.extend(ext.names);
                stats.extension_records_merged += 1;
            }
        }
    }

    // Apply continuation sparse/compressed extent bytes ONLY when no `lowest_vcn == 0` attribute
    // supplied NTFS's total `compressed_size` (prevents 2x double-counting on multi-extent sparse files).
    for base in &mut base_records {
        if !base.has_total_compressed_size && base.continuation_sparse_allocated > 0 {
            base.allocated_size = base
                .allocated_size
                .saturating_add(base.continuation_sparse_allocated);
        }
    }

    drop(frn_to_base_idx);

    // Phase 3: Allocate TreeArena and insert all nodes (Pass 1 of two-pass linking).
    let mut arena = TreeArena::with_capacity(base_records.len() + 64);
    arena.set_path_separator(config.path_separator);

    let root_mtime = base_records
        .iter()
        .find(|r| r.frn == ROOT_DIR_FRN)
        .map(|r| r.mtime)
        .unwrap_or(0);
    let root_id = arena.add_root(&config.root_name, root_mtime, NodeFlags::empty())?;

    let mut frn_to_node: Vec<NodeId> = vec![NodeId::NONE; table_len];
    if (ROOT_DIR_FRN as usize) < frn_to_node.len() {
        frn_to_node[ROOT_DIR_FRN as usize] = root_id;
    }

    // Track `parent_frn` for each inserted node (u64::MAX means parent is already finalized).
    let mut pending_parent_frn: Vec<u64> = Vec::with_capacity(base_records.len() + 64);
    pending_parent_frn.push(u64::MAX); // root_id
    let mut hard_link_pairs: Vec<(NodeId, NodeId)> = Vec::new();

    let mut metadata_dir_id: Option<NodeId> = None;
    let get_or_create_metadata_dir =
        |arena: &mut TreeArena,
         meta_slot: &mut Option<NodeId>,
         pending: &mut Vec<u64>|
         -> Result<NodeId> {
            if let Some(id) = *meta_slot {
                return Ok(id);
            }
            let id = arena.add_node(NodeInput::dir(
                root_id,
                NTFS_METADATA_DIR_NAME,
                0,
                NodeFlags::SYSTEM,
            ))?;
            pending.push(u64::MAX);
            *meta_slot = Some(id);
            Ok(id)
        };

    for rec in &base_records {
        if rec.frn == ROOT_DIR_FRN {
            continue;
        }

        let resolved_names = resolve_file_names(&rec.names);
        let is_system_meta = rec.frn < FIRST_USER_FRN;

        if is_system_meta {
            if !config.include_ntfs_metadata {
                continue;
            }
            let meta_parent =
                get_or_create_metadata_dir(&mut arena, &mut metadata_dir_id, &mut pending_parent_frn)?;
            let fallback_name;
            let name = match resolved_names.first() {
                Some(n) if !n.name.is_empty() => n.name.as_str(),
                _ => {
                    fallback_name = format!("$Meta_{}", rec.frn);
                    fallback_name.as_str()
                }
            };
            let input = if rec.is_directory {
                NodeInput::dir(meta_parent, name, rec.mtime, rec.flags | NodeFlags::SYSTEM)
            } else {
                NodeInput::file(
                    meta_parent,
                    name,
                    rec.logical_size,
                    rec.allocated_size,
                    rec.mtime,
                    rec.flags | NodeFlags::SYSTEM,
                )
            };
            let node_id = arena.add_node(input)?;
            pending_parent_frn.push(u64::MAX); // already linked to metadata dir
            if (rec.frn as usize) < frn_to_node.len() {
                frn_to_node[rec.frn as usize] = node_id;
            }
            continue;
        }

        if resolved_names.is_empty() {
            if config.include_ntfs_metadata && (rec.allocated_size > 0 || rec.logical_size > 0) {
                let meta_parent = get_or_create_metadata_dir(
                    &mut arena,
                    &mut metadata_dir_id,
                    &mut pending_parent_frn,
                )?;
                let orphan_name = format!("$Orphan_{}", rec.frn);
                let node_id = arena.add_node(NodeInput::file(
                    meta_parent,
                    &orphan_name,
                    rec.logical_size,
                    rec.allocated_size,
                    rec.mtime,
                    rec.flags | NodeFlags::SYSTEM,
                ))?;
                pending_parent_frn.push(u64::MAX);
                if (rec.frn as usize) < frn_to_node.len() {
                    frn_to_node[rec.frn as usize] = node_id;
                }
                stats.orphan_entries += 1;
            }
            continue;
        }

        let mut primary_node_id = NodeId::NONE;
        for (link_idx, fn_entry) in resolved_names.into_iter().enumerate() {
            // Directories only ever have one canonical link in NTFS.
            if link_idx > 0 && rec.is_directory {
                break;
            }

            let is_hardlink_dup = link_idx > 0;
            let (logical_size, allocated_size, flags) = if rec.is_directory {
                (0, 0, rec.flags | NodeFlags::DIRECTORY)
            } else if is_hardlink_dup {
                stats.hard_link_entries += 1;
                (rec.logical_size, 0, rec.flags | NodeFlags::HARD_LINK_DUP)
            } else {
                (rec.logical_size, rec.allocated_size, rec.flags)
            };

            let node_id = arena.add_node(NodeInput {
                parent: NodeId::NONE,
                name: &fn_entry.name,
                logical_size,
                allocated_size,
                mtime: if rec.mtime != 0 { rec.mtime } else { fn_entry.mtime },
                flags,
            })?;
            pending_parent_frn.push(fn_entry.parent_frn);

            if link_idx == 0 {
                primary_node_id = node_id;
                if (rec.frn as usize) < frn_to_node.len() {
                    frn_to_node[rec.frn as usize] = node_id;
                }
            } else if record_hardlink_pairs && primary_node_id.is_some() {
                hard_link_pairs.push((node_id, primary_node_id));
            }
        }
    }

    // Phase 4 (Pass 2 of two-pass linking): Resolve every node's parent NodeId via dense `frn_to_node`.
    let node_count = arena.len();
    for idx in 0..node_count {
        let p_frn = pending_parent_frn[idx];
        if p_frn == u64::MAX {
            continue;
        }
        let self_id = NodeId(idx as u32);
        let parent_id = if p_frn == ROOT_DIR_FRN {
            root_id
        } else if (p_frn as usize) < frn_to_node.len() {
            let candidate = frn_to_node[p_frn as usize];
            if candidate.is_some() && candidate != self_id {
                candidate
            } else {
                NodeId::NONE
            }
        } else {
            NodeId::NONE
        };

        if parent_id.is_some() {
            arena[self_id].parent = parent_id;
        } else if config.include_ntfs_metadata {
            let meta_parent =
                get_or_create_metadata_dir(&mut arena, &mut metadata_dir_id, &mut pending_parent_frn)?;
            arena[self_id].parent = meta_parent;
            stats.orphan_entries += 1;
        }
    }

    // Phase 5: Detect orphan subtrees or parent cycles in O(N).
    resolve_orphan_chains(
        &mut arena,
        root_id,
        &mut metadata_dir_id,
        config.include_ntfs_metadata,
        &mut stats,
    )?;

    arena.rebuild_children_index();
    Ok((arena, stats, hard_link_pairs))
}

/// Ensures no cycles exist and handles disconnected subtrees whose ancestor chain never reaches `root_id`.
fn resolve_orphan_chains(
    arena: &mut TreeArena,
    root_id: NodeId,
    metadata_dir_id: &mut Option<NodeId>,
    include_ntfs_metadata: bool,
    stats: &mut MftBuildStats,
) -> Result<()> {
    const UNKNOWN: u8 = 0;
    const VISITING: u8 = 1;
    const REACHES_ROOT: u8 = 2;
    const ORPHAN: u8 = 3;

    let initial_len = arena.len();
    let mut state = vec![UNKNOWN; initial_len];
    state[root_id.index()] = REACHES_ROOT;
    if let Some(meta_id) = *metadata_dir_id {
        state[meta_id.index()] = REACHES_ROOT;
    }

    let mut path_stack: Vec<usize> = Vec::with_capacity(32);

    for start in 0..initial_len {
        if state[start] != UNKNOWN {
            continue;
        }

        path_stack.clear();
        let mut curr = start;
        let outcome = loop {
            if curr >= initial_len {
                break ORPHAN;
            }
            match state[curr] {
                REACHES_ROOT => break REACHES_ROOT,
                ORPHAN | VISITING => break ORPHAN,
                _ => {
                    state[curr] = VISITING;
                    path_stack.push(curr);
                    let parent = arena[NodeId(curr as u32)].parent;
                    if parent.is_none() || parent.index() >= initial_len {
                        break ORPHAN;
                    }
                    curr = parent.index();
                }
            }
        };

        if outcome == REACHES_ROOT {
            for &idx in &path_stack {
                state[idx] = REACHES_ROOT;
            }
        } else if include_ntfs_metadata {
            // Re-attach the top-most orphan in this chain under `[System / NTFS Metadata]`.
            let top_orphan = *path_stack.last().expect("path_stack non-empty");
            let meta_id = match *metadata_dir_id {
                Some(id) => id,
                None => {
                    let id = arena.add_node(NodeInput::dir(
                        root_id,
                        NTFS_METADATA_DIR_NAME,
                        0,
                        NodeFlags::SYSTEM,
                    ))?;
                    *metadata_dir_id = Some(id);
                    id
                }
            };
            arena[NodeId(top_orphan as u32)].parent = meta_id;
            stats.orphan_entries += 1;
            for &idx in &path_stack {
                state[idx] = REACHES_ROOT;
            }
        } else {
            for &idx in &path_stack {
                state[idx] = ORPHAN;
                arena[NodeId(idx as u32)].parent = NodeId::NONE;
            }
        }
    }

    Ok(())
}

/// Extracts a compact [`TreeArena`] containing only the subtree under `relative_components`
/// (matched ASCII case-insensitively on NTFS), renaming the subtree root to `new_root_name`.
pub fn extract_subtree(
    full_arena: &TreeArena,
    relative_components: &[String],
    new_root_name: &str,
) -> Result<Option<TreeArena>> {
    extract_subtree_with_hardlinks(full_arena, &[], relative_components, new_root_name)
}

/// Extracts a subtree while promoting hard-link duplicates whose primary link lies *outside*
/// the extracted subtree (for example, `.venv` files hard-linked to `%LOCALAPPDATA%\uv\cache`).
///
/// If multiple hard links of the same external file appear inside the subtree, only the first
/// link is promoted so within-subtree deduplication remains exact.
pub fn extract_subtree_with_hardlinks(
    full_arena: &TreeArena,
    hard_link_pairs: &[(NodeId, NodeId)],
    relative_components: &[String],
    new_root_name: &str,
) -> Result<Option<TreeArena>> {
    if relative_components.is_empty() {
        return Ok(None);
    }

    let mut current = full_arena.root();
    if current.is_none() {
        return Ok(None);
    }

    for comp in relative_components {
        let next = full_arena
            .children(current)
            .iter()
            .copied()
            .find(|&child_id| full_arena.name(child_id).eq_ignore_ascii_case(comp));
        match next {
            Some(found) => current = found,
            None => return Ok(None),
        }
    }

    let sub_root = current;

    // If hard-link lineage was provided, determine which nodes live inside the target subtree
    // so we can promote any hard link whose primary resides outside this subtree.
    let (in_subtree, dup_to_primary) = if !hard_link_pairs.is_empty() {
        let mut mask = vec![false; full_arena.len()];
        let mut mark_q = VecDeque::with_capacity(256);
        mask[sub_root.index()] = true;
        mark_q.push_back(sub_root);
        while let Some(id) = mark_q.pop_front() {
            for &child in full_arena.children(id) {
                let c_idx = child.index();
                if c_idx < mask.len() && !mask[c_idx] {
                    mask[c_idx] = true;
                    if full_arena[child].is_dir() {
                        mark_q.push_back(child);
                    }
                }
            }
        }
        let mut map = HashMap::new();
        for &(dup, primary) in hard_link_pairs {
            if dup.index() < mask.len() && mask[dup.index()] {
                map.insert(dup, primary);
            }
        }
        (mask, map)
    } else {
        (Vec::new(), HashMap::new())
    };
    let mut promoted_primaries: HashSet<NodeId> = HashSet::new();

    let mut sub = TreeArena::with_capacity(1024);
    sub.set_path_separator(full_arena.path_separator());

    let root_node = &full_arena[sub_root];
    let new_root = sub.add_root(new_root_name, root_node.mtime, root_node.flags)?;

    let mut queue: VecDeque<(NodeId, NodeId)> = VecDeque::with_capacity(256);
    queue.push_back((sub_root, new_root));

    while let Some((old_parent, new_parent)) = queue.pop_front() {
        for &old_child in full_arena.children(old_parent) {
            let n = &full_arena[old_child];
            let child_name = full_arena.name(old_child);
            let mut allocated_size = n.allocated_size;
            let mut flags = n.flags;

            if n.is_hard_link_dup()
                && let Some(&primary_id) = dup_to_primary.get(&old_child)
                && primary_id.index() < in_subtree.len()
                && !in_subtree[primary_id.index()]
                && promoted_primaries.insert(primary_id)
            {
                flags.remove(NodeFlags::HARD_LINK_DUP);
                allocated_size = full_arena[primary_id].allocated_size;
            }

            let new_child = sub.add_node(NodeInput {
                parent: new_parent,
                name: child_name,
                logical_size: n.logical_size,
                allocated_size,
                mtime: n.mtime,
                flags,
            })?;
            if n.is_dir() {
                queue.push_back((old_child, new_child));
            }
        }
    }

    sub.rebuild_children_index();
    Ok(Some(sub))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mft::parser::ParsedFileName;
    use dmap_core::SizeMetric;

    fn make_rec(
        frn: u64,
        base_frn: u64,
        is_dir: bool,
        logical: u64,
        allocated: u64,
        names: Vec<(u64, &str)>,
    ) -> ParsedMftRecord {
        ParsedMftRecord {
            frn,
            base_frn,
            is_directory: is_dir,
            logical_size: logical,
            allocated_size: allocated,
            has_total_compressed_size: false,
            continuation_sparse_allocated: 0,
            mtime: 1_700_000_000,
            has_std_info_mtime: true,
            flags: if is_dir {
                NodeFlags::DIRECTORY
            } else {
                NodeFlags::empty()
            },
            reparse_tag: None,
            names: names
                .into_iter()
                .map(|(p, n)| ParsedFileName {
                    parent_frn: p,
                    namespace: 1,
                    name: n.to_string(),
                    mtime: 1_700_000_000,
                })
                .collect(),
            attr_list_entries: Vec::new(),
            has_attribute_list: false,
        }
    }

    #[test]
    fn merges_extension_records_handles_out_of_order_parents_hardlinks_and_orphans() {
        let records = vec![
            // System metadata file FRN 0 ($MFT)
            make_rec(0, 0, false, 65_536, 65_536, vec![(ROOT_DIR_FRN, "$MFT")]),
            // Root FRN 5
            make_rec(ROOT_DIR_FRN, 0, true, 0, 0, vec![(ROOT_DIR_FRN, ".")]),
            // Child file inserted BEFORE its parent directory (FRN 50)
            // Also has a hard link in root (FRN 5) and an extension record (FRN 99) adding 4096 bytes (e.g. ADS).
            make_rec(
                60,
                0,
                false,
                10_000,
                12_288,
                vec![(50, "big.bin"), (ROOT_DIR_FRN, "big_link.bin")],
            ),
            // Extension record for FRN 60 (e.g. from $ATTRIBUTE_LIST)
            make_rec(99, 60, false, 500, 4_096, vec![]),
            // Parent directory FRN 50 discovered AFTER child FRN 60
            make_rec(50, 0, true, 0, 0, vec![(ROOT_DIR_FRN, "Projects")]),
            // Orphan file whose parent FRN 999 does not exist
            make_rec(70, 0, false, 2_048, 4_096, vec![(999, "orphan.dat")]),
        ];

        let cfg = MftTreeBuildConfig {
            root_name: r"C:\".into(),
            include_ntfs_metadata: true,
            path_separator: '\\',
        };

        let (mut arena, build_stats) = build_tree_from_mft_records(vec![records], 128, &cfg).unwrap();
        let agg = arena.aggregate(SizeMetric::Allocated);

        assert_eq!(build_stats.extension_records_merged, 1);
        assert_eq!(build_stats.hard_link_entries, 1);
        assert_eq!(build_stats.orphan_entries, 1);

        // Total allocated = $MFT (65536) + big.bin (12288 + 4096 = 16384, hard link NOT double counted) + orphan (4096)
        assert_eq!(agg.total_allocated_bytes, 65_536 + 16_384 + 4_096);
        assert_eq!(agg.total_logical_bytes, 65_536 + 10_500 + 2_048);
        assert_eq!(agg.hard_link_duplicates, 1);

        // Subtree extraction for C:\Projects
        let mut sub = extract_subtree(&arena, &["projects".into()], r"C:\Projects")
            .unwrap()
            .expect("Projects subtree should be found");
        let sub_agg = sub.aggregate(SizeMetric::Allocated);
        assert_eq!(sub_agg.total_allocated_bytes, 16_384);
        assert_eq!(sub_agg.total_files, 1);
    }

    #[test]
    fn sparse_continuation_extents_do_not_double_count_when_total_compressed_size_present() {
        let mut sparse_base = make_rec(60, 0, false, 8_000_000, 4_096_000, vec![(ROOT_DIR_FRN, "vm.qcow2")]);
        sparse_base.has_total_compressed_size = true;

        let mut sparse_ext = make_rec(61, 60, false, 0, 0, vec![]);
        sparse_ext.continuation_sparse_allocated = 4_096_000;

        // Legacy sparse file WITHOUT total compressed_size should still sum continuation bytes.
        let legacy_base = make_rec(70, 0, false, 16_384, 4_096, vec![(ROOT_DIR_FRN, "legacy.bin")]);
        let mut legacy_ext = make_rec(71, 70, false, 0, 0, vec![]);
        legacy_ext.continuation_sparse_allocated = 8_192;

        let records = vec![
            make_rec(ROOT_DIR_FRN, 0, true, 0, 0, vec![(ROOT_DIR_FRN, ".")]),
            sparse_base,
            sparse_ext,
            legacy_base,
            legacy_ext,
        ];
        let cfg = MftTreeBuildConfig {
            root_name: r"C:\".into(),
            include_ntfs_metadata: false,
            path_separator: '\\',
        };
        let (mut arena, _stats) = build_tree_from_mft_records(vec![records], 128, &cfg).unwrap();
        let agg = arena.aggregate(SizeMetric::Allocated);

        // vm.qcow2 = 4_096_000 (NOT 8_192_000), legacy.bin = 4_096 + 8_192 = 12_288
        assert_eq!(agg.total_allocated_bytes, 4_096_000 + 12_288);
    }

    #[test]
    fn subtree_extraction_promotes_hardlinks_whose_primary_is_outside_subtree() {
        let records = vec![
            make_rec(ROOT_DIR_FRN, 0, true, 0, 0, vec![(ROOT_DIR_FRN, ".")]),
            make_rec(20, 0, true, 0, 0, vec![(ROOT_DIR_FRN, "Cache")]),
            make_rec(30, 0, true, 0, 0, vec![(ROOT_DIR_FRN, "Workspace")]),
            // Primary hard link is in C:\Cache; two secondary links live inside C:\Workspace.
            make_rec(
                40,
                0,
                false,
                30_000,
                32_768,
                vec![
                    (20, "tool.exe"),
                    (30, "venv_a_tool.exe"),
                    (30, "venv_b_tool.exe"),
                ],
            ),
        ];

        let cfg = MftTreeBuildConfig {
            root_name: r"C:\".into(),
            include_ntfs_metadata: false,
            path_separator: '\\',
        };
        let (arena, _stats, links) =
            build_tree_from_mft_records_with_links(vec![records], 128, &cfg).unwrap();

        let mut sub = extract_subtree_with_hardlinks(
            &arena,
            &links,
            &["Workspace".into()],
            r"C:\Workspace",
        )
        .unwrap()
        .expect("Workspace subtree should exist");

        let agg = sub.aggregate(SizeMetric::Allocated);
        // Exactly ONE of the two in-subtree links should be promoted to primary; the second stays deduped.
        assert_eq!(agg.total_files, 2);
        assert_eq!(agg.hard_link_duplicates, 1);
        assert_eq!(agg.total_allocated_bytes, 32_768);
        assert_eq!(agg.total_logical_bytes, 30_000);
    }
}
