//! Lock-free scan progress counters, live top-level directory telemetry, and throttled channel
//! reporting shared by all scan engines.

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// High-level lifecycle phase of an active scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScanPhase {
    Initializing,
    ReadingMft,
    BuildingTree,
    WalkingFilesystem,
    Aggregating,
    Completed,
    Cancelled,
}

impl fmt::Display for ScanPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initializing => f.write_str("Initializing"),
            Self::ReadingMft => f.write_str("Reading NTFS $MFT"),
            Self::BuildingTree => f.write_str("Building directory tree"),
            Self::WalkingFilesystem => f.write_str("Scanning filesystem"),
            Self::Aggregating => f.write_str("Aggregating sizes"),
            Self::Completed => f.write_str("Completed"),
            Self::Cancelled => f.write_str("Cancelled"),
        }
    }
}

/// Live scanning state of a top-level item (directory or file) while a scan is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveItemStatus {
    /// Directory is queued and waiting for a worker thread.
    Queued,
    /// Directory (or its subtree) is actively being scanned right now.
    Scanning,
    /// Item (file or completed directory subtree) has finished scanning.
    Done,
    /// Access was denied on the directory itself.
    AccessDenied,
}

/// Live per-entry snapshot for direct children of the scan target (WinDirStat-style live tree).
#[derive(Debug, Clone)]
pub struct LiveScanEntry {
    pub name: String,
    pub is_dir: bool,
    pub allocated_size: u64,
    pub logical_size: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub mtime: i64,
    pub status: LiveItemStatus,
    pub active_workers: u32,
}

/// Initialization descriptor for one top-level live entry registered when root enumeration finishes.
pub(crate) struct LiveEntryInit {
    pub name: String,
    pub is_dir: bool,
    pub allocated_size: u64,
    pub logical_size: u64,
    pub mtime: i64,
    pub initial_pending_dirs: u64,
    /// When `true` (used by NTFS `$MFT` mode), directories render as `Scanning` until MFT finishes.
    pub fixed_scanning: bool,
}

struct LiveSlot {
    name: String,
    is_dir: bool,
    mtime: i64,
    fixed_scanning: bool,
    allocated_size: AtomicU64,
    logical_size: AtomicU64,
    file_count: AtomicU64,
    dir_count: AtomicU64,
    pending_dirs: AtomicU64,
    active_workers: AtomicU32,
    access_denied: AtomicBool,
}

/// Snapshot of live scan metrics emitted to callers (GUI live tree + status bar / CLI progress).
#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    pub files_scanned: u64,
    pub dirs_scanned: u64,
    /// Total allocated (on-disk) bytes scanned so far.
    pub bytes_scanned: u64,
    /// Total logical bytes scanned so far.
    pub logical_bytes_scanned: u64,
    pub mft_records_processed: u64,
    pub mft_records_total: u64,
    /// Expected total allocated bytes for the scan (volume used bytes when the target is a volume
    /// root), or `0` when unknown. Drives the estimated progress bar for directory walks.
    pub estimated_total_bytes: u64,
    pub access_denied_count: u64,
    pub elapsed: Duration,
    pub files_per_sec: f64,
    /// Live top-level children of the scan target sorted by size descending.
    pub live_entries: Vec<LiveScanEntry>,
    /// Most recently entered active directory path (for status bar telemetry).
    pub current_path: Option<String>,
}

/// How far along a scan is, as far as it can be known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProgressEstimate {
    /// Exact fraction (NTFS `$MFT` records processed / total records).
    Exact(f32),
    /// Approximate fraction from bytes scanned / volume used bytes. Capped below `1.0` because
    /// some used space (metadata, shadow copies, inaccessible folders) is never seen by a walk.
    Approximate(f32),
    /// No basis for an estimate (e.g. a subfolder walk).
    Unknown,
}

/// Highest fraction an [`ProgressEstimate::Approximate`] value may report before completion.
const MAX_APPROX_FRACTION: f32 = 0.99;

impl ScanProgress {
    /// Returns the best available progress estimate for this snapshot.
    pub fn estimate(&self) -> ProgressEstimate {
        if self.mft_records_total > 0 {
            let f = self.mft_records_processed as f32 / self.mft_records_total as f32;
            return ProgressEstimate::Exact(f.clamp(0.0, 1.0));
        }
        if matches!(self.phase, ScanPhase::Completed) {
            return ProgressEstimate::Exact(1.0);
        }
        if self.estimated_total_bytes > 0 {
            let f = (self.bytes_scanned as f64 / self.estimated_total_bytes as f64) as f32;
            return ProgressEstimate::Approximate(f.clamp(0.0, MAX_APPROX_FRACTION));
        }
        ProgressEstimate::Unknown
    }
}

/// Shared lock-free atomic progress tracker with time-throttled emission to an optional channel.
pub(crate) struct ProgressTracker {
    start: Instant,
    interval: Duration,
    files_scanned: AtomicU64,
    dirs_scanned: AtomicU64,
    bytes_scanned: AtomicU64,
    logical_bytes_scanned: AtomicU64,
    mft_records_processed: AtomicU64,
    mft_records_total: AtomicU64,
    estimated_total_bytes: AtomicU64,
    access_denied_count: AtomicU64,
    live_slots: OnceLock<Vec<LiveSlot>>,
    current_path: Mutex<Option<String>>,
    emitter: Option<Mutex<(Instant, Sender<ScanProgress>)>>,
}

impl ProgressTracker {
    pub fn new(interval: Duration, tx: Option<Sender<ScanProgress>>) -> Self {
        let now = Instant::now();
        let emitter = tx.map(|sender| {
            // Allow immediate first emit by backdating the last emit timestamp.
            let initial_ts = now.checked_sub(interval).unwrap_or(now);
            Mutex::new((initial_ts, sender))
        });

        Self {
            start: now,
            interval,
            files_scanned: AtomicU64::new(0),
            dirs_scanned: AtomicU64::new(0),
            bytes_scanned: AtomicU64::new(0),
            logical_bytes_scanned: AtomicU64::new(0),
            mft_records_processed: AtomicU64::new(0),
            mft_records_total: AtomicU64::new(0),
            estimated_total_bytes: AtomicU64::new(0),
            access_denied_count: AtomicU64::new(0),
            live_slots: OnceLock::new(),
            current_path: Mutex::new(None),
            emitter,
        }
    }

    #[inline]
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    #[inline]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn set_mft_total(&self, total: u64) {
        self.mft_records_total.store(total, Ordering::Relaxed);
    }

    /// Sets the expected total allocated bytes (volume used bytes for a volume-root scan).
    #[inline]
    pub fn set_estimated_total_bytes(&self, total: u64) {
        self.estimated_total_bytes.store(total, Ordering::Relaxed);
    }

    /// Registers the direct children of the scan target once so subsequent worker updates are
    /// completely lock-free via `OnceLock::get()`.
    pub fn register_live_entries(&self, entries: Vec<LiveEntryInit>) {
        if self.emitter.is_none() || entries.is_empty() {
            return;
        }
        let slots: Vec<LiveSlot> = entries
            .into_iter()
            .map(|e| LiveSlot {
                name: e.name,
                is_dir: e.is_dir,
                mtime: e.mtime,
                fixed_scanning: e.fixed_scanning,
                allocated_size: AtomicU64::new(e.allocated_size),
                logical_size: AtomicU64::new(e.logical_size),
                file_count: AtomicU64::new(0),
                dir_count: AtomicU64::new(0),
                pending_dirs: AtomicU64::new(e.initial_pending_dirs),
                active_workers: AtomicU32::new(0),
                access_denied: AtomicBool::new(false),
            })
            .collect();
        let _ = self.live_slots.set(slots);
    }

    #[inline]
    pub fn live_dir_enter(&self, slot_idx: u32, path: &Path) {
        let Some(slots) = self.live_slots.get() else {
            return;
        };
        if let Some(slot) = slots.get(slot_idx as usize) {
            slot.active_workers.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut guard) = self.current_path.try_lock() {
            *guard = Some(path.to_string_lossy().into_owned());
        }
    }

    #[inline]
    pub fn live_dir_add_batch(
        &self,
        slot_idx: u32,
        files: u64,
        dirs: u64,
        queued_subdirs: u64,
        allocated: u64,
        logical: u64,
    ) {
        let Some(slots) = self.live_slots.get() else {
            return;
        };
        if let Some(slot) = slots.get(slot_idx as usize) {
            if files > 0 {
                slot.file_count.fetch_add(files, Ordering::Relaxed);
            }
            if dirs > 0 {
                slot.dir_count.fetch_add(dirs, Ordering::Relaxed);
            }
            if queued_subdirs > 0 {
                slot.pending_dirs
                    .fetch_add(queued_subdirs, Ordering::Relaxed);
            }
            if allocated > 0 {
                slot.allocated_size.fetch_add(allocated, Ordering::Relaxed);
            }
            if logical > 0 {
                slot.logical_size.fetch_add(logical, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn live_dir_mark_denied(&self, slot_idx: u32) {
        let Some(slots) = self.live_slots.get() else {
            return;
        };
        if let Some(slot) = slots.get(slot_idx as usize) {
            slot.access_denied.store(true, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn live_dir_exit(&self, slot_idx: u32) {
        let Some(slots) = self.live_slots.get() else {
            return;
        };
        if let Some(slot) = slots.get(slot_idx as usize) {
            slot.active_workers.fetch_sub(1, Ordering::Relaxed);
            slot.pending_dirs.fetch_sub(1, Ordering::Relaxed);
        }
    }

    #[inline]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn add_mft_batch(
        &self,
        records: u64,
        files: u64,
        dirs: u64,
        allocated_bytes: u64,
        logical_bytes: u64,
    ) {
        self.mft_records_processed
            .fetch_add(records, Ordering::Relaxed);
        self.files_scanned.fetch_add(files, Ordering::Relaxed);
        self.dirs_scanned.fetch_add(dirs, Ordering::Relaxed);
        self.bytes_scanned
            .fetch_add(allocated_bytes, Ordering::Relaxed);
        self.logical_bytes_scanned
            .fetch_add(logical_bytes, Ordering::Relaxed);
    }

    #[inline]
    pub fn add_walk_batch(
        &self,
        files: u64,
        dirs: u64,
        allocated_bytes: u64,
        logical_bytes: u64,
    ) {
        if files > 0 {
            self.files_scanned.fetch_add(files, Ordering::Relaxed);
        }
        if dirs > 0 {
            self.dirs_scanned.fetch_add(dirs, Ordering::Relaxed);
        }
        if allocated_bytes > 0 {
            self.bytes_scanned
                .fetch_add(allocated_bytes, Ordering::Relaxed);
        }
        if logical_bytes > 0 {
            self.logical_bytes_scanned
                .fetch_add(logical_bytes, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn inc_access_denied(&self) {
        self.access_denied_count.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn access_denied_count(&self) -> u64 {
        self.access_denied_count.load(Ordering::Relaxed)
    }

    /// Emits a progress snapshot if at least `interval` has elapsed since the previous emit.
    pub fn maybe_emit(&self, phase: ScanPhase) {
        let Some(emitter) = &self.emitter else {
            return;
        };
        let Ok(mut guard) = emitter.try_lock() else {
            return;
        };
        let now = Instant::now();
        if now.duration_since(guard.0) >= self.interval {
            guard.0 = now;
            let _ = guard.1.send(self.snapshot(phase));
        }
    }

    /// Unconditionally emits a progress snapshot (used on phase transitions / completion).
    pub fn emit_force(&self, phase: ScanPhase) {
        let Some(emitter) = &self.emitter else {
            return;
        };
        if let Ok(mut guard) = emitter.lock() {
            guard.0 = Instant::now();
            let _ = guard.1.send(self.snapshot(phase));
        }
    }

    fn snapshot(&self, phase: ScanPhase) -> ScanProgress {
        let elapsed = self.start.elapsed();
        let files_scanned = self.files_scanned.load(Ordering::Relaxed);
        let dirs_scanned = self.dirs_scanned.load(Ordering::Relaxed);
        let bytes_scanned = self.bytes_scanned.load(Ordering::Relaxed);
        let logical_bytes_scanned = self.logical_bytes_scanned.load(Ordering::Relaxed);
        let mft_records_processed = self.mft_records_processed.load(Ordering::Relaxed);
        let mft_records_total = self.mft_records_total.load(Ordering::Relaxed);
        let estimated_total_bytes = self.estimated_total_bytes.load(Ordering::Relaxed);
        let access_denied_count = self.access_denied_count.load(Ordering::Relaxed);
        let secs = elapsed.as_secs_f64();
        let files_per_sec = if secs > 0.000_1 {
            (files_scanned + dirs_scanned) as f64 / secs
        } else {
            0.0
        };

        let mut live_entries = if let Some(slots) = self.live_slots.get() {
            slots
                .iter()
                .map(|s| {
                    let active_workers = s.active_workers.load(Ordering::Relaxed);
                    let pending = s.pending_dirs.load(Ordering::Relaxed);
                    let denied = s.access_denied.load(Ordering::Relaxed);
                    let status = if !s.is_dir {
                        LiveItemStatus::Done
                    } else if denied {
                        LiveItemStatus::AccessDenied
                    } else if s.fixed_scanning {
                        if matches!(phase, ScanPhase::Completed) {
                            LiveItemStatus::Done
                        } else {
                            LiveItemStatus::Scanning
                        }
                    } else if active_workers > 0 {
                        LiveItemStatus::Scanning
                    } else if pending > 0 {
                        LiveItemStatus::Queued
                    } else {
                        LiveItemStatus::Done
                    };
                    LiveScanEntry {
                        name: s.name.clone(),
                        is_dir: s.is_dir,
                        allocated_size: s.allocated_size.load(Ordering::Relaxed),
                        logical_size: s.logical_size.load(Ordering::Relaxed),
                        file_count: s.file_count.load(Ordering::Relaxed),
                        dir_count: s.dir_count.load(Ordering::Relaxed),
                        mtime: s.mtime,
                        status,
                        active_workers,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        // Keep live list ordered like WinDirStat: largest items first, with active directories
        // visible ahead of 0-byte queued directories.
        live_entries.sort_unstable_by(|a, b| {
            b.allocated_size
                .cmp(&a.allocated_size)
                .then_with(|| b.logical_size.cmp(&a.logical_size))
                .then_with(|| {
                    let rank = |st: LiveItemStatus| match st {
                        LiveItemStatus::Scanning => 0u8,
                        LiveItemStatus::Done => 1u8,
                        LiveItemStatus::Queued => 2u8,
                        LiveItemStatus::AccessDenied => 3u8,
                    };
                    rank(a.status).cmp(&rank(b.status))
                })
                .then_with(|| a.name.cmp(&b.name))
        });

        let current_path = self
            .current_path
            .try_lock()
            .ok()
            .and_then(|g| g.clone());

        ScanProgress {
            phase,
            files_scanned,
            dirs_scanned,
            bytes_scanned,
            logical_bytes_scanned,
            mft_records_processed,
            mft_records_total,
            estimated_total_bytes,
            access_denied_count,
            elapsed,
            files_per_sec,
            live_entries,
            current_path,
        }
    }
}
