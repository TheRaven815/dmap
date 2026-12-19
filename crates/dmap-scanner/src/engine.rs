//! Abstract scan interface, automatic engine selection, options, and unified results.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use dmap_core::{DmapError, ExtStat, Result, SizeMetric, TreeArena, VolumeInfo};
use tracing::info;

use crate::fallback;
use crate::mft;
use crate::progress::{ProgressTracker, ScanPhase, ScanProgress};
use crate::volume::volume_for_path;

/// Maximum number of individual access-denied path records retained in [`ScanSummary`].
/// The exact total count is always preserved in `access_denied_count`.
pub const MAX_RECORDED_ACCESS_DENIED: usize = 10_000;

/// Scanning backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanEngineKind {
    /// Automatically pick NTFS `$MFT` raw reading when eligible and fastest, otherwise Parallel Fallback.
    #[default]
    Auto,
    /// Force Windows NTFS `$MFT` raw volume reader (requires Administrator privileges on local NTFS).
    NtfsMft,
    /// Force cross-platform parallel filesystem walker.
    ParallelFallback,
}

impl fmt::Display for ScanEngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("Auto"),
            Self::NtfsMft => f.write_str("NTFS $MFT Raw"),
            Self::ParallelFallback => f.write_str("Parallel Fallback"),
        }
    }
}

/// Heuristic policy when scanning a subfolder on an elevated local NTFS volume under [`ScanEngineKind::Auto`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SubfolderMftPolicy {
    /// Use `$MFT` + subtree filter for large top-level directories; use Parallel Fallback for smaller/deep folders.
    #[default]
    Auto,
    /// Always scan `$MFT` and filter to the target subfolder when elevated on local NTFS.
    AlwaysMft,
    /// Always use Parallel Fallback for subfolders (reserve `$MFT` strictly for volume roots).
    AlwaysFallback,
}

/// Configuration for [`scan_path`].
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Engine selection strategy (default: [`ScanEngineKind::Auto`]).
    pub engine: ScanEngineKind,
    /// Subfolder heuristic when elevated on NTFS (default: [`SubfolderMftPolicy::Auto`]).
    pub subfolder_mft_policy: SubfolderMftPolicy,
    /// Primary size metric used for sorting children and extension percentages.
    pub sort_metric: SizeMetric,
    /// Include named Alternate Data Streams (ADS) in NTFS `$MFT` size calculations (default: `true`).
    pub include_ads: bool,
    /// Include NTFS system metadata (`$MFT`, `$LogFile`, `$Bitmap`, orphans) under
    /// `[System / NTFS Metadata]` in `$MFT` scans (default: `true`).
    pub include_ntfs_metadata: bool,
    /// Attach `[Free Space]` and `[Unknown / Reserved]` virtual nodes when scanning a full volume root.
    pub include_space_nodes: bool,
    /// Deduplicate hard links in Fallback mode (MFT mode always deduplicates at zero extra cost).
    pub deduplicate_hard_links: bool,
    /// Optional worker thread count override (`None` = auto-tuned by CPU & drive type).
    pub max_threads: Option<usize>,
    /// Read chunk size in bytes for sequential `$MFT` streaming (default: 4 MiB).
    pub mft_chunk_size: usize,
    /// Minimum interval between [`ScanProgress`] channel updates (default: 50 ms).
    pub progress_interval: Duration,
    /// Optional folder/file exclusion patterns (exact names, globs like `*.tmp`, or path prefixes).
    pub exclude_patterns: Vec<String>,
    /// Descend into other filesystems mounted below the scan target (Linux/Unix only, default:
    /// `false`, like `du -x`). Kernel pseudo filesystems (`/proc`, `/sys`, `/dev`, ...) are
    /// never descended. On Windows, mounted folders are reparse points and are never followed.
    pub cross_mount_points: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            engine: ScanEngineKind::Auto,
            subfolder_mft_policy: SubfolderMftPolicy::Auto,
            sort_metric: SizeMetric::Allocated,
            include_ads: true,
            include_ntfs_metadata: true,
            include_space_nodes: false,
            deduplicate_hard_links: true,
            max_threads: None,
            mft_chunk_size: 4 * 1024 * 1024,
            progress_interval: Duration::from_millis(50),
            exclude_patterns: Vec::new(),
            cross_mount_points: false,
        }
    }
}

/// A single directory or file that could not be opened due to OS permissions.
#[derive(Debug, Clone)]
pub struct AccessDeniedEntry {
    pub path: PathBuf,
    pub reason: String,
}

/// Completed scan metrics and metadata.
#[derive(Debug, Clone)]
pub struct ScanSummary {
    pub target: PathBuf,
    pub engine_used: ScanEngineKind,
    pub volume: Option<VolumeInfo>,
    pub elapsed: Duration,
    pub total_logical_bytes: u64,
    pub total_allocated_bytes: u64,
    pub total_files: u64,
    pub total_dirs: u64,
    pub hard_link_duplicates: u64,
    pub access_denied_count: u64,
    pub access_denied_paths: Vec<AccessDeniedEntry>,
    pub mft_records_total: u64,
    pub mft_records_used: u64,
    pub ext_stats: Vec<ExtStat>,
}

/// Output of a completed scan: flat [`TreeArena`] plus [`ScanSummary`].
#[derive(Debug, Clone)]
pub struct ScanResult {
    pub arena: TreeArena,
    pub summary: ScanSummary,
}

/// Determines which concrete scan engine (`NtfsMft` or `ParallelFallback`) will run for `target`.
pub fn select_engine(
    target: &Path,
    volume: Option<&VolumeInfo>,
    options: &ScanOptions,
) -> ScanEngineKind {
    match options.engine {
        ScanEngineKind::NtfsMft => ScanEngineKind::NtfsMft,
        ScanEngineKind::ParallelFallback => ScanEngineKind::ParallelFallback,
        ScanEngineKind::Auto => {
            let Some(vol) = volume else {
                return ScanEngineKind::ParallelFallback;
            };
            if !vol.can_use_mft_now() {
                return ScanEngineKind::ParallelFallback;
            }
            if is_volume_root(target, vol) {
                return ScanEngineKind::NtfsMft;
            }
            match options.subfolder_mft_policy {
                SubfolderMftPolicy::AlwaysMft => ScanEngineKind::NtfsMft,
                SubfolderMftPolicy::AlwaysFallback => ScanEngineKind::ParallelFallback,
                SubfolderMftPolicy::Auto => {
                    if should_use_mft_for_subfolder(target, vol) {
                        ScanEngineKind::NtfsMft
                    } else {
                        ScanEngineKind::ParallelFallback
                    }
                }
            }
        }
    }
}

/// Scans `target` (a drive root, mount point, or subdirectory) using the best available engine,
/// returning a fully aggregated, sorted [`TreeArena`] and [`ScanSummary`].
///
/// Setting `cancel` to `true` from any thread aborts the scan cleanly and returns
/// `Err(DmapError::ScanCancelled)` after releasing all OS handles and worker threads.
pub fn scan_path(
    target: &Path,
    options: &ScanOptions,
    cancel: Arc<AtomicBool>,
    progress_tx: Option<Sender<ScanProgress>>,
) -> Result<ScanResult> {
    if cancel.load(Ordering::Relaxed) {
        return Err(DmapError::ScanCancelled);
    }

    let tracker = ProgressTracker::new(options.progress_interval, progress_tx);
    tracker.emit_force(ScanPhase::Initializing);

    // Validate target exists (canonicalize gracefully falls back on raw/UNC/special paths).
    let target_meta = std::fs::metadata(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            DmapError::AccessDenied {
                path: target.to_path_buf(),
            }
        } else {
            DmapError::io(target, err)
        }
    })?;

    if !target_meta.is_dir() {
        return Err(DmapError::Io {
            path: Some(target.to_path_buf()),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "scan target must be a directory or volume root",
            ),
        });
    }

    let volume = volume_for_path(target).ok().flatten();
    let chosen = select_engine(target, volume.as_ref(), options);

    if let Some(vol) = volume.as_ref()
        && is_volume_root(target, vol)
    {
        tracker.set_estimated_total_bytes(vol.used_bytes());
    }

    info!(
        target = %target.display(),
        engine = %chosen,
        "starting scan"
    );

    let mut result = match chosen {
        ScanEngineKind::NtfsMft => {
            mft::scan_ntfs_mft(target, volume.as_ref(), options, &cancel, &tracker)?
        }
        ScanEngineKind::ParallelFallback | ScanEngineKind::Auto => {
            fallback::scan_fallback(target, volume.as_ref(), options, &cancel, &tracker)?
        }
    };

    if cancel.load(Ordering::Relaxed) {
        tracker.emit_force(ScanPhase::Cancelled);
        return Err(DmapError::ScanCancelled);
    }

    if options.include_space_nodes
        && let Some(vol) = volume.as_ref()
        && is_volume_root(target, vol)
    {
        result
            .arena
            .attach_volume_space_nodes(vol, options.sort_metric)?;
    }

    result.summary.elapsed = tracker.elapsed();
    tracker.emit_force(ScanPhase::Completed);

    info!(
        target = %target.display(),
        engine = %result.summary.engine_used,
        files = result.summary.total_files,
        dirs = result.summary.total_dirs,
        allocated_bytes = result.summary.total_allocated_bytes,
        elapsed_ms = result.summary.elapsed.as_millis(),
        "scan completed"
    );

    Ok(result)
}

/// Returns `true` if `target` refers to the root of `volume` (e.g. `C:\`, `C:`, `/`).
pub fn is_volume_root(target: &Path, volume: &VolumeInfo) -> bool {
    let target_norm = normalize_comparable_path(target);
    volume
        .mount_points
        .iter()
        .any(|mp| normalize_comparable_path(mp) == target_norm)
}

/// Computes the relative path components from `volume.mount_point` down to `target`.
/// Returns an empty `Vec` if `target` is the volume root itself.
pub(crate) fn relative_components_from_volume(target: &Path, volume: &VolumeInfo) -> Vec<String> {
    let canonical = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let target_str = strip_extended_prefix(&canonical);
    let target_cmp = normalize_comparable_path(&canonical);

    // Find the matching mount point prefix.
    let mut best_mp_len = 0usize;
    let mut best_mp_raw = "";
    for mp in &volume.mount_points {
        let mp_cmp = normalize_comparable_path(mp);
        if target_cmp == mp_cmp {
            return Vec::new();
        }
        let prefix_matches = if mp_cmp.ends_with(['\\', '/']) {
            target_cmp.starts_with(&mp_cmp)
        } else {
            target_cmp
                .strip_prefix(&mp_cmp)
                .is_some_and(|rest| rest.starts_with(['\\', '/']))
        };
        if prefix_matches && mp_cmp.len() > best_mp_len {
            best_mp_len = mp_cmp.len();
            best_mp_raw = mp.to_str().unwrap_or("");
        }
    }

    if best_mp_len == 0 {
        return Vec::new();
    }

    let mp_stripped = best_mp_raw.strip_prefix(r"\\?\").unwrap_or(best_mp_raw);
    let rest = if target_str.len() >= mp_stripped.len() {
        &target_str[mp_stripped.len()..]
    } else {
        ""
    };

    rest.split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Quick heuristic for `SubfolderMftPolicy::Auto`: if `target` is a direct child of the volume root
/// (depth 1, e.g. `C:\Windows`, `C:\Program Files`) and has at least 32 immediate entries,
/// scanning `$MFT` + filtering is typically much faster than walking tens of thousands of directories.
fn should_use_mft_for_subfolder(target: &Path, volume: &VolumeInfo) -> bool {
    let rel = relative_components_from_volume(target, volume);
    if rel.len() != 1 {
        return false;
    }
    const IMMEDIATE_ENTRY_THRESHOLD: usize = 32;
    let Ok(rd) = std::fs::read_dir(target) else {
        return false;
    };
    rd.take(IMMEDIATE_ENTRY_THRESHOLD).count() >= IMMEDIATE_ENTRY_THRESHOLD
}

pub(crate) fn strip_extended_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
            stripped.to_string()
        } else {
            s.into_owned()
        }
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

fn normalize_comparable_path(path: &Path) -> String {
    let raw = strip_extended_prefix(path);
    #[cfg(windows)]
    {
        let mut norm = raw.replace('/', "\\").to_ascii_uppercase();
        // Normalize "C:" -> "C:\"
        let bytes = norm.as_bytes();
        if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            norm.push('\\');
        } else if norm.len() > 3 && norm.ends_with('\\') {
            norm.pop();
        }
        norm
    }
    #[cfg(not(windows))]
    {
        if raw.len() > 1 && raw.ends_with('/') {
            raw[..raw.len() - 1].to_string()
        } else {
            raw
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmap_core::{DriveKind, FileSystemType, MftEligibility};

    fn fake_ntfs_volume(eligible: bool) -> VolumeInfo {
        VolumeInfo {
            mount_point: PathBuf::from(r"C:\"),
            mount_points: vec![PathBuf::from(r"C:\")],
            volume_id: Some(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\".into()),
            device_path: Some(r"\\.\C:".into()),
            label: "OS".into(),
            fs_type: FileSystemType::Ntfs,
            drive_kind: DriveKind::Fixed,
            total_bytes: 500_000_000_000,
            free_bytes: 100_000_000_000,
            available_bytes: 100_000_000_000,
            cluster_size: 4096,
            mft_eligibility: if eligible {
                MftEligibility::Eligible
            } else {
                MftEligibility::RequiresElevation
            },
        }
    }

    #[test]
    fn engine_selection_picks_mft_for_elevated_ntfs_root() {
        let vol = fake_ntfs_volume(true);
        let opts = ScanOptions::default();
        assert_eq!(
            select_engine(Path::new(r"C:\"), Some(&vol), &opts),
            ScanEngineKind::NtfsMft
        );
    }

    #[test]
    fn engine_selection_picks_fallback_when_unprivileged_or_non_ntfs() {
        let vol = fake_ntfs_volume(false);
        let opts = ScanOptions::default();
        assert_eq!(
            select_engine(Path::new(r"C:\"), Some(&vol), &opts),
            ScanEngineKind::ParallelFallback
        );
        assert_eq!(
            select_engine(Path::new(r"\\server\share"), None, &opts),
            ScanEngineKind::ParallelFallback
        );
    }
}
