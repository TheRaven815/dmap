//! Volume discovery and high-speed filesystem scanning engines for `dmap`.
//!
//! Provides:
//! - Cross-platform volume/mount discovery and privilege detection ([`volume`])
//! - Unified scan interface, automatic engine selection, cancellation & live progress ([`engine`], [`progress`])
//! - Windows NTFS `$MFT` raw reader, complete record parser & dense `Vec<u32>` tree builder ([`mft`])
//! - Cross-platform work-stealing parallel filesystem walker ([`fallback`])

pub mod engine;
pub mod fallback;
pub mod mft;
pub mod progress;
pub mod volume;

pub use engine::{
    AccessDeniedEntry, ScanEngineKind, ScanOptions, ScanResult, ScanSummary, SubfolderMftPolicy,
    is_volume_root, scan_path, select_engine,
};
pub use progress::{LiveItemStatus, LiveScanEntry, ProgressEstimate, ScanPhase, ScanProgress};
pub use volume::{discover_volumes, is_elevated, volume_for_path};
