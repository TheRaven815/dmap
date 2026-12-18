//! Cross-platform work-stealing parallel filesystem scanner (Fallback engine).
//!
//! Used automatically when running without Administrator elevation, on non-NTFS filesystems
//! (FAT32/exFAT/ReFS/ext4/APFS/SMB), on small/deep subfolders, or when explicitly requested.

#[cfg(windows)]
mod windows;

#[cfg(unix)]
mod unix;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

use dmap_core::{
    DmapError, DriveKind, ExcludeMatcher, NodeFlags, NodeId, NodeInput, Result, TreeArena,
    VolumeInfo,
};
use rustc_hash::FxHashSet;
use tracing::debug;

use crate::engine::{
    AccessDeniedEntry, MAX_RECORDED_ACCESS_DENIED, ScanEngineKind, ScanOptions, ScanResult,
    ScanSummary, strip_extended_prefix,
};
use crate::progress::{LiveEntryInit, ProgressTracker, ScanPhase};

pub(crate) enum ReadDirError {
    AccessDenied(String),
    Other(String),
}

pub(crate) struct DirEntryInfo {
    pub name: String,
    pub full_path: Option<PathBuf>,
    pub logical_size: u64,
    pub allocated_size: u64,
    pub mtime: i64,
    pub flags: NodeFlags,
    pub hard_link_key: Option<(u64, u64)>,
}

struct DirTask {
    dir_id: u32,
    path: PathBuf,
    /// Index into `ProgressTracker::live_slots` for this subtree's top-level root (`u32::MAX` for scan root).
    top_slot: u32,
    /// `true` only for the direct child directory itself (so nested AccessDenied does not flag the whole top dir).
    is_top_root: bool,
}

struct RawWalkNode {
    /// Assigned directory ID if this node is a directory (used for zero-lock linking).
    dir_id: Option<u32>,
    parent_dir_id: u32,
    name: String,
    logical_size: u64,
    allocated_size: u64,
    mtime: i64,
    flags: NodeFlags,
    hard_link_key: Option<(u64, u64)>,
}

struct WorkQueueState {
    queue: VecDeque<DirTask>,
    active_workers: usize,
    done: bool,
}

/// Shared concurrent directory queue with condition-variable wakeup and instant cancellation.
struct SharedWorkQueue {
    state: Mutex<WorkQueueState>,
    cv: Condvar,
}

impl SharedWorkQueue {
    fn new(root_task: DirTask) -> Self {
        let mut queue = VecDeque::with_capacity(1024);
        queue.push_back(root_task);
        Self {
            state: Mutex::new(WorkQueueState {
                queue,
                active_workers: 0,
                done: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn pop(&self, cancel: &AtomicBool) -> Option<DirTask> {
        let mut guard = self.state.lock().expect("work queue mutex poisoned");
        loop {
            if cancel.load(Ordering::Relaxed) || guard.done {
                return None;
            }
            if let Some(task) = guard.queue.pop_front() {
                guard.active_workers += 1;
                return Some(task);
            }
            if guard.active_workers == 0 {
                guard.done = true;
                self.cv.notify_all();
                return None;
            }
            guard = self.cv.wait(guard).expect("work queue condvar poisoned");
        }
    }

    fn push_many(&self, tasks: &mut Vec<DirTask>) {
        if tasks.is_empty() {
            return;
        }
        let mut guard = self.state.lock().expect("work queue mutex poisoned");
        for t in tasks.drain(..) {
            guard.queue.push_back(t);
        }
        self.cv.notify_all();
    }

    fn complete_one(&self) {
        let mut guard = self.state.lock().expect("work queue mutex poisoned");
        guard.active_workers = guard.active_workers.saturating_sub(1);
        if guard.active_workers == 0 && guard.queue.is_empty() {
            guard.done = true;
            self.cv.notify_all();
        }
    }

    fn wake_all_for_cancel(&self) {
        let mut guard = self.state.lock().expect("work queue mutex poisoned");
        guard.done = true;
        guard.queue.clear();
        self.cv.notify_all();
    }
}

/// Scans `target` in parallel across worker threads, deduplicating hard links, skipping
/// reparse/symlink loops, tracking access-denied paths, and aggregating sizes into [`TreeArena`].
pub(crate) fn scan_fallback(
    target: &Path,
    volume: Option<&VolumeInfo>,
    options: &ScanOptions,
    cancel: &AtomicBool,
    tracker: &ProgressTracker,
) -> Result<ScanResult> {
    let cluster_size = volume
        .map(|v| v.cluster_size as u64)
        .filter(|&c| c > 0)
        .unwrap_or(4096);

    let thread_count = choose_thread_count(volume, options.max_threads);
    // FAT12/16/32 and exFAT cannot hold hard links: skip the per-file handle open used to read
    // link counts on Windows (a large speedup on USB sticks and SD cards).
    let dedup_hard_links = options.deduplicate_hard_links
        && volume.is_none_or(|v| v.fs_type.supports_hard_links());
    let mount_boundaries = collect_mount_boundaries(target, options.cross_mount_points);
    debug!(
        target = %target.display(),
        thread_count,
        cluster_size,
        dedup_hardlinks = dedup_hard_links,
        mount_boundaries = mount_boundaries.len(),
        "starting parallel fallback walk"
    );

    tracker.emit_force(ScanPhase::WalkingFilesystem);

    let work_queue = SharedWorkQueue::new(DirTask {
        dir_id: 0,
        path: target.to_path_buf(),
        top_slot: u32::MAX,
        is_top_root: false,
    });
    let next_dir_id = AtomicU32::new(1);
    let exclude_matcher = ExcludeMatcher::from_patterns(&options.exclude_patterns);

    let mut worker_nodes: Vec<Vec<RawWalkNode>> = Vec::with_capacity(thread_count);
    let mut denied_dir_ids: Vec<u32> = Vec::new();
    let mut denied_entries: Vec<AccessDeniedEntry> = Vec::new();

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(thread_count);

        for _ in 0..thread_count {
            let wq = &work_queue;
            let next_id = &next_dir_id;
            let dedup_hl = dedup_hard_links;
            let matcher = &exclude_matcher;
            let boundaries = &mount_boundaries;

            handles.push(scope.spawn(move || {
                let mut local_nodes: Vec<RawWalkNode> = Vec::with_capacity(4096);
                let mut local_stack: Vec<DirTask> = Vec::with_capacity(128);
                let mut overflow_tasks: Vec<DirTask> = Vec::with_capacity(64);
                let mut local_denied_ids: Vec<u32> = Vec::new();
                let mut local_denied_entries: Vec<AccessDeniedEntry> = Vec::new();

                while let Some(mut task) = wq.pop(cancel) {
                    // Process `task` plus depth-first local work while sharing excess subdirectories
                    // with idle workers (lightweight work-stealing).
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            wq.wake_all_for_cancel();
                            break;
                        }

                        let is_root = task.dir_id == 0;
                        if task.top_slot != u32::MAX {
                            tracker.live_dir_enter(task.top_slot, &task.path);
                        }

                        match read_dir_platform(&task.path, cluster_size, dedup_hl) {
                            Ok(entries) => {
                                let mut batch_files: u64 = 0;
                                let mut batch_dirs: u64 = 0;
                                let mut batch_bytes: u64 = 0;
                                let mut batch_logical: u64 = 0;
                                let mut queued_subdirs: u64 = 0;
                                let mut root_live_inits: Vec<LiveEntryInit> = if is_root {
                                    Vec::with_capacity(entries.len())
                                } else {
                                    Vec::new()
                                };

                                for mut entry in entries {
                                    // Another filesystem mounted here: show the mount point but
                                    // never descend (same as Windows mounted-folder reparse points).
                                    if !boundaries.is_empty()
                                        && entry.full_path.as_ref().is_some_and(|p| boundaries.contains(p))
                                    {
                                        entry.flags |= NodeFlags::REPARSE_POINT;
                                    }

                                    if !matcher.is_empty() {
                                        let candidate_path = entry
                                            .full_path
                                            .clone()
                                            .unwrap_or_else(|| task.path.join(&entry.name));
                                        if matcher.is_excluded(&entry.name, Some(&candidate_path)) {
                                            continue;
                                        }
                                    }

                                    let is_dir = entry.flags.contains(NodeFlags::DIRECTORY);
                                    let is_reparse = entry.flags.contains(NodeFlags::REPARSE_POINT);

                                    let child_top_slot = if is_root {
                                        let slot = root_live_inits.len() as u32;
                                        let will_recurse = is_dir && !is_reparse && entry.full_path.is_some();
                                        root_live_inits.push(LiveEntryInit {
                                            name: entry.name.clone(),
                                            is_dir,
                                            allocated_size: if is_dir { 0 } else { entry.allocated_size },
                                            logical_size: if is_dir { 0 } else { entry.logical_size },
                                            mtime: entry.mtime,
                                            initial_pending_dirs: u64::from(will_recurse),
                                            fixed_scanning: false,
                                        });
                                        slot
                                    } else {
                                        task.top_slot
                                    };

                                    let assigned_dir_id = if is_dir {
                                        batch_dirs += 1;
                                        let cid = next_id.fetch_add(1, Ordering::Relaxed);
                                        // Never recurse into symlinks / junctions / mount points.
                                        if !is_reparse
                                            && let Some(child_path) = entry.full_path
                                        {
                                            queued_subdirs += 1;
                                            let child_task = DirTask {
                                                dir_id: cid,
                                                path: child_path,
                                                top_slot: child_top_slot,
                                                is_top_root: is_root,
                                            };
                                            // Fan out all direct top-level directories across worker threads
                                            // immediately for better parallelism and rich live WinDirStat feedback.
                                            if !is_root && local_stack.len() < 4 {
                                                local_stack.push(child_task);
                                            } else {
                                                overflow_tasks.push(child_task);
                                            }
                                        }
                                        Some(cid)
                                    } else {
                                        batch_files += 1;
                                        batch_bytes =
                                            batch_bytes.saturating_add(entry.allocated_size);
                                        batch_logical =
                                            batch_logical.saturating_add(entry.logical_size);
                                        None
                                    };

                                    local_nodes.push(RawWalkNode {
                                        dir_id: assigned_dir_id,
                                        parent_dir_id: task.dir_id,
                                        name: entry.name,
                                        logical_size: entry.logical_size,
                                        allocated_size: entry.allocated_size,
                                        mtime: entry.mtime,
                                        flags: entry.flags,
                                        hard_link_key: entry.hard_link_key,
                                    });
                                }

                                if is_root {
                                    tracker.register_live_entries(root_live_inits);
                                } else if task.top_slot != u32::MAX {
                                    tracker.live_dir_add_batch(
                                        task.top_slot,
                                        batch_files,
                                        batch_dirs,
                                        queued_subdirs,
                                        batch_bytes,
                                        batch_logical,
                                    );
                                }

                                if !overflow_tasks.is_empty() {
                                    wq.push_many(&mut overflow_tasks);
                                }

                                tracker.add_walk_batch(
                                    batch_files,
                                    batch_dirs,
                                    batch_bytes,
                                    batch_logical,
                                );
                                if is_root {
                                    tracker.emit_force(ScanPhase::WalkingFilesystem);
                                } else {
                                    tracker.maybe_emit(ScanPhase::WalkingFilesystem);
                                }
                            }
                            Err(ReadDirError::AccessDenied(reason)) => {
                                tracker.inc_access_denied();
                                if task.is_top_root && task.top_slot != u32::MAX {
                                    tracker.live_dir_mark_denied(task.top_slot);
                                }
                                local_denied_ids.push(task.dir_id);
                                if local_denied_entries.len() < MAX_RECORDED_ACCESS_DENIED {
                                    local_denied_entries.push(AccessDeniedEntry {
                                        path: task.path,
                                        reason,
                                    });
                                }
                            }
                            Err(ReadDirError::Other(reason)) => {
                                debug!(
                                    path = %task.path.display(),
                                    reason = %reason,
                                    "directory read failed; skipping"
                                );
                            }
                        }

                        if task.top_slot != u32::MAX {
                            tracker.live_dir_exit(task.top_slot);
                        }

                        if cancel.load(Ordering::Relaxed) {
                            wq.wake_all_for_cancel();
                            break;
                        }

                        if let Some(next_local) = local_stack.pop() {
                            task = next_local;
                        } else {
                            break;
                        }
                    }

                    wq.complete_one();
                }

                (local_nodes, local_denied_ids, local_denied_entries)
            }));
        }

        for h in handles {
            if let Ok((nodes, d_ids, d_entries)) = h.join() {
                worker_nodes.push(nodes);
                denied_dir_ids.extend(d_ids);
                for entry in d_entries {
                    if denied_entries.len() < MAX_RECORDED_ACCESS_DENIED {
                        denied_entries.push(entry);
                    }
                }
            }
        }
    });

    if cancel.load(Ordering::Relaxed) {
        return Err(DmapError::ScanCancelled);
    }

    tracker.emit_force(ScanPhase::BuildingTree);

    let total_raw_nodes: usize = worker_nodes.iter().map(Vec::len).sum();
    let total_dirs_allocated = next_dir_id.load(Ordering::Relaxed) as usize;

    let mut arena = TreeArena::with_capacity(total_raw_nodes + 1);
    let root_label = strip_extended_prefix(target);
    let root_id = arena.add_root(&root_label, 0, NodeFlags::empty())?;

    let mut dir_id_to_node: Vec<NodeId> = vec![NodeId::NONE; total_dirs_allocated.max(1)];
    dir_id_to_node[0] = root_id;

    // Two-pass linking into TreeArena + zero-contention hard-link deduplication.
    let mut pending_parent_dir_id: Vec<u32> = Vec::with_capacity(total_raw_nodes + 1);
    pending_parent_dir_id.push(u32::MAX); // root

    let mut seen_hard_links: FxHashSet<(u64, u64)> = FxHashSet::default();

    for batch in worker_nodes {
        for item in batch {
            let (allocated_size, flags) = if let Some(hl_key) = item.hard_link_key {
                if !seen_hard_links.insert(hl_key) {
                    // Already counted this file on disk; mark duplicate and zero allocated size.
                    (0, item.flags | NodeFlags::HARD_LINK_DUP)
                } else {
                    (item.allocated_size, item.flags)
                }
            } else {
                (item.allocated_size, item.flags)
            };

            let node_id = arena.add_node(NodeInput {
                parent: NodeId::NONE,
                name: &item.name,
                logical_size: item.logical_size,
                allocated_size,
                mtime: item.mtime,
                flags,
            })?;
            pending_parent_dir_id.push(item.parent_dir_id);

            if let Some(did) = item.dir_id
                && (did as usize) < dir_id_to_node.len()
            {
                dir_id_to_node[did as usize] = node_id;
            }
        }
    }

    // Resolve all parent pointers in O(N).
    for (idx, &parent_did) in pending_parent_dir_id.iter().enumerate() {
        if parent_did == u32::MAX {
            continue;
        }
        if let Some(&parent_node) = dir_id_to_node.get(parent_did as usize)
            && parent_node.is_some()
        {
            arena[NodeId(idx as u32)].parent = parent_node;
        }
    }

    // Mark access-denied directory nodes.
    for did in denied_dir_ids {
        if let Some(&node_id) = dir_id_to_node.get(did as usize)
            && node_id.is_some()
        {
            arena[node_id].flags |= NodeFlags::ACCESS_DENIED;
        }
    }

    tracker.emit_force(ScanPhase::Aggregating);
    let agg = arena.aggregate(options.sort_metric);

    let summary = ScanSummary {
        target: target.to_path_buf(),
        engine_used: ScanEngineKind::ParallelFallback,
        volume: volume.cloned(),
        elapsed: tracker.elapsed(),
        total_logical_bytes: agg.total_logical_bytes,
        total_allocated_bytes: agg.total_allocated_bytes,
        total_files: agg.total_files,
        total_dirs: agg.total_dirs,
        hard_link_duplicates: agg.hard_link_duplicates,
        access_denied_count: tracker.access_denied_count(),
        access_denied_paths: denied_entries,
        mft_records_total: 0,
        mft_records_used: 0,
        ext_stats: agg.ext_stats,
    };

    Ok(ScanResult { arena, summary })
}

/// Quickly reads direct children of `target` (< 1 ms) to populate the live GUI tree during
/// NTFS `$MFT` streaming before the full tree is assembled.
#[cfg(windows)]
pub(crate) fn seed_live_root_entries(
    target: &Path,
    cluster_size: u64,
    matcher: &ExcludeMatcher,
    tracker: &ProgressTracker,
) {
    let Ok(entries) = read_dir_platform(target, cluster_size.max(512), false) else {
        return;
    };
    let mut inits = Vec::with_capacity(entries.len());
    for entry in entries {
        if !matcher.is_empty() {
            let candidate = entry
                .full_path
                .clone()
                .unwrap_or_else(|| target.join(&entry.name));
            if matcher.is_excluded(&entry.name, Some(&candidate)) {
                continue;
            }
        }
        let is_dir = entry.flags.contains(NodeFlags::DIRECTORY);
        let is_reparse = entry.flags.contains(NodeFlags::REPARSE_POINT);
        inits.push(LiveEntryInit {
            name: entry.name,
            is_dir,
            allocated_size: if is_dir { 0 } else { entry.allocated_size },
            logical_size: if is_dir { 0 } else { entry.logical_size },
            mtime: entry.mtime,
            initial_pending_dirs: 0,
            fixed_scanning: is_dir && !is_reparse,
        });
    }
    tracker.register_live_entries(inits);
}

fn read_dir_platform(
    dir_path: &Path,
    cluster_size: u64,
    deduplicate_hard_links: bool,
) -> std::result::Result<Vec<DirEntryInfo>, ReadDirError> {
    #[cfg(windows)]
    {
        windows::read_directory_entries(dir_path, cluster_size, deduplicate_hard_links)
    }
    #[cfg(unix)]
    {
        unix::read_directory_entries(dir_path, cluster_size, deduplicate_hard_links)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (dir_path, cluster_size, deduplicate_hard_links);
        Ok(Vec::new())
    }
}

/// Paths of other filesystems mounted strictly below `target`, expressed the way the walker
/// builds child paths (`target.join(relative)`), so they can be matched without syscalls.
///
/// With `cross_mount_points == false` every foreign mount is a boundary (like `du -x`);
/// otherwise only kernel pseudo filesystems (`proc`, `sysfs`, `devtmpfs`, ...) are, so scanning
/// `/` never wanders into `/proc/kcore` or `/sys`.
fn collect_mount_boundaries(target: &Path, cross_mount_points: bool) -> FxHashSet<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let mut set = FxHashSet::default();
        let Ok(canonical) = std::fs::canonicalize(target) else {
            return set;
        };
        for entry in crate::volume::read_mount_table() {
            if cross_mount_points
                && !crate::volume::is_pseudo_fs(&entry.fs_type)
                && !["/proc", "/sys", "/dev"]
                    .iter()
                    .any(|p| entry.mount_point.starts_with(p))
            {
                continue;
            }
            let Ok(rel) = entry.mount_point.strip_prefix(&canonical) else {
                continue;
            };
            if rel.as_os_str().is_empty() {
                continue;
            }
            set.insert(target.join(rel));
        }
        set
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target, cross_mount_points);
        FxHashSet::default()
    }
}

fn choose_thread_count(volume: Option<&VolumeInfo>, override_threads: Option<usize>) -> usize {
    if let Some(n) = override_threads {
        return n.clamp(1, 32);
    }

    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let Some(vol) = volume else {
        return cpus.clamp(2, 8);
    };

    match vol.drive_kind {
        DriveKind::CdRom => 1,
        DriveKind::Removable | DriveKind::Network => cpus.clamp(2, 4),
        DriveKind::Fixed | DriveKind::RamDisk => {
            #[cfg(windows)]
            if let Some(dev) = vol.device_path.as_deref()
                && windows::detect_seek_penalty(dev) == Some(true)
            {
                // Spinning HDD: limit concurrency to avoid random disk-head thrashing.
                return 3;
            }
            cpus.clamp(4, 16)
        }
        DriveKind::Unknown => cpus.clamp(2, 8),
    }
}
