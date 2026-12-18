//! Windows NTFS `$MFT` raw scanning engine (WizTree-style).
//!
//! The binary record parser ([`parser`]) and dense `Vec<u32>` tree builder ([`tree_builder`])
//! are platform-independent pure Rust so they can be thoroughly tested with synthetic NTFS MFT
//! fixtures on any OS and without Administrator privileges.

pub mod parser;
pub mod tree_builder;

#[cfg(windows)]
mod reader_windows;

use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::atomic::Ordering;

use dmap_core::{DmapError, Result, VolumeInfo};
#[cfg(windows)]
use dmap_core::ExcludeMatcher;

#[cfg(windows)]
use crate::engine::{
    ScanEngineKind, ScanSummary, relative_components_from_volume,
    strip_extended_prefix,
};
use crate::engine::{ScanOptions, ScanResult};
use crate::progress::ProgressTracker;
#[cfg(windows)]
use crate::progress::ScanPhase;

/// Executes a raw NTFS `$MFT` scan for `target`.
pub(crate) fn scan_ntfs_mft(
    target: &Path,
    volume: Option<&VolumeInfo>,
    options: &ScanOptions,
    cancel: &AtomicBool,
    tracker: &ProgressTracker,
) -> Result<ScanResult> {
    #[cfg(not(windows))]
    {
        let _ = (volume, options, cancel, tracker);
        Err(DmapError::UnsupportedFileSystem {
            target: target.display().to_string(),
            fs_type: "NTFS $MFT raw reading is only supported on Windows".into(),
        })
    }

    #[cfg(windows)]
    {
        let Some(vol) = volume else {
            return Err(DmapError::UnsupportedFileSystem {
                target: target.display().to_string(),
                fs_type: "unknown / non-local volume".into(),
            });
        };

        if !vol.fs_type.is_ntfs() {
            return Err(DmapError::UnsupportedFileSystem {
                target: target.display().to_string(),
                fs_type: vol.fs_type.to_string(),
            });
        }

        if !vol.can_use_mft_now() {
            return Err(DmapError::ElevationRequired {
                target: vol
                    .device_path
                    .clone()
                    .unwrap_or_else(|| target.display().to_string()),
            });
        }

        let matcher = ExcludeMatcher::from_patterns(&options.exclude_patterns);
        crate::fallback::seed_live_root_entries(
            target,
            u64::from(vol.cluster_size.max(4096)),
            &matcher,
            tracker,
        );
        tracker.emit_force(ScanPhase::ReadingMft);

        let raw = reader_windows::read_and_parse_mft(
            vol,
            options.include_ads,
            options.mft_chunk_size,
            options.max_threads,
            cancel,
            tracker,
        )?;

        if cancel.load(Ordering::Relaxed) {
            return Err(DmapError::ScanCancelled);
        }

        tracker.emit_force(ScanPhase::BuildingTree);
        let root_name = vol.mount_point.to_string_lossy().into_owned();
        let build_cfg = tree_builder::MftTreeBuildConfig {
            root_name,
            include_ntfs_metadata: options.include_ntfs_metadata,
            path_separator: '\\',
        };

        let rel_components = relative_components_from_volume(target, vol);
        let (mut arena, _build_stats, hard_link_pairs) = if rel_components.is_empty() {
            let (a, s) = tree_builder::build_tree_from_mft_records(
                raw.worker_batches,
                raw.total_records,
                &build_cfg,
            )?;
            (a, s, Vec::new())
        } else {
            tree_builder::build_tree_from_mft_records_with_links(
                raw.worker_batches,
                raw.total_records,
                &build_cfg,
            )?
        };

        if cancel.load(Ordering::Relaxed) {
            return Err(DmapError::ScanCancelled);
        }

        // If target is a subfolder of the volume, extract only that subtree cleanly
        // (promoting hard links whose primary copy lies outside the requested subfolder).
        if !rel_components.is_empty() {
            let sub_root_name = strip_extended_prefix(target);
            if let Some(sub_arena) = tree_builder::extract_subtree_with_hardlinks(
                &arena,
                &hard_link_pairs,
                &rel_components,
                &sub_root_name,
            )? {
                arena = sub_arena;
            }
        }

        // Apply user-configured exclusion rules if any were provided.
        if !matcher.is_empty() {
            arena = arena.filter_excluded(&matcher)?;
        }

        tracker.emit_force(ScanPhase::Aggregating);
        let agg = arena.aggregate(options.sort_metric);

        let summary = ScanSummary {
            target: target.to_path_buf(),
            engine_used: ScanEngineKind::NtfsMft,
            volume: Some(vol.clone()),
            elapsed: tracker.elapsed(),
            total_logical_bytes: agg.total_logical_bytes,
            total_allocated_bytes: agg.total_allocated_bytes,
            total_files: agg.total_files,
            total_dirs: agg.total_dirs,
            hard_link_duplicates: agg.hard_link_duplicates,
            access_denied_count: tracker.access_denied_count(),
            access_denied_paths: Vec::new(),
            mft_records_total: raw.total_records,
            mft_records_used: raw.used_records,
            ext_stats: agg.ext_stats,
        };

        Ok(ScanResult { arena, summary })
    }
}
