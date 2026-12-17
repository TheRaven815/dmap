use std::path::PathBuf;

use thiserror::Error;

use crate::node::NodeId;

/// Unified result type for `dmap` operations.
pub type Result<T> = std::result::Result<T, DmapError>;

/// Structured error hierarchy shared across `dmap` crates.
#[derive(Debug, Error)]
pub enum DmapError {
    /// Underlying OS I/O error with optional path context.
    #[error("I/O error{}: {source}", path.as_ref().map(|p| format!(" at '{}'", p.display())).unwrap_or_default())]
    Io {
        path: Option<PathBuf>,
        #[source]
        source: std::io::Error,
    },

    /// Access to a path or volume was denied by the operating system.
    #[error("access denied: '{}'", path.display())]
    AccessDenied { path: PathBuf },

    /// Operation requires administrator/elevated privileges (e.g. raw `$MFT` access).
    #[error("administrator privileges required for '{target}'")]
    ElevationRequired { target: String },

    /// Volume or target uses a file system unsupported by the requested engine.
    #[error("unsupported file system '{fs_type}' on '{target}'")]
    UnsupportedFileSystem { target: String, fs_type: String },

    /// Corrupted or unreadable NTFS MFT record.
    #[error("invalid MFT record {record_index}: {reason}")]
    InvalidMftRecord { record_index: u64, reason: String },

    /// Arena backing storage exceeded its fixed-width index capacity.
    #[error("{kind} arena capacity exceeded (limit: {limit})")]
    ArenaCapacityExceeded { kind: &'static str, limit: usize },

    /// File or directory name exceeds the `u16` byte length limit.
    #[error("entry name too long: {len} bytes (max {max} bytes)")]
    NameTooLong { len: usize, max: usize },

    /// Referenced [`NodeId`] does not exist in the arena.
    #[error("invalid node id: {0:?}")]
    InvalidNodeId(NodeId),

    /// Failed to query system volumes or mount points.
    #[error("volume discovery failed: {0}")]
    VolumeDiscovery(String),

    /// Scan was cancelled by user request.
    #[error("scan cancelled")]
    ScanCancelled,

    /// Snapshot serialization, deserialization, or validation failed.
    #[error("snapshot error: {0}")]
    Snapshot(String),

    /// Exporting scan or diff results failed.
    #[error("export error: {0}")]
    Export(String),
}

impl DmapError {
    /// Creates an [`DmapError::Io`] attached to a path.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: Some(path.into()),
            source,
        }
    }
}

impl From<std::io::Error> for DmapError {
    fn from(source: std::io::Error) -> Self {
        Self::Io { path: None, source }
    }
}
