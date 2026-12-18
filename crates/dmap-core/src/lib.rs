//! Core data model, flat arena tree, string pool, extension interner, and shared types for `dmap`.

pub mod aggregate;
pub mod arena;
pub mod diff;
pub mod error;
pub mod exclude;
pub mod export;
pub mod ext;
pub mod logging;
pub mod node;
pub mod search;
pub mod snapshot;
pub mod string_arena;
pub mod units;
#[cfg(feature = "update-check")]
pub mod update;
pub mod volume;

pub use aggregate::{
    AggregationSummary, ExtStat, FREE_SPACE_NODE_NAME, SizeMetric, SortColumn, SubtreeDelta,
    UNKNOWN_SPACE_NODE_NAME,
};
pub use arena::{ArenaMemoryStats, TreeArena};
pub use diff::{
    DiffEntry, DiffOptions, DiffSortColumn, DiffStatus, SnapshotDiff, compute_snapshot_diff,
    export_diff_csv, export_diff_json,
};
pub use error::{DmapError, Result};
pub use exclude::{ExcludeMatcher, normalize_separators};
pub use export::{ExportMetadata, ExportOptions, export_csv, export_json};
pub use ext::{ExtId, ExtInterner, extract_extension};
pub use node::{Node, NodeFlags, NodeId, NodeInput};
pub use search::{
    NodeKindFilter, SearchFilter, SearchMode, SearchOutcome, SearchSummary,
    contains_ascii_case_insensitive, execute_search, parse_date_utc, parse_extensions_input,
    parse_size_input, wildcard_matches_ci,
};
pub use snapshot::{
    LoadedSnapshot, SNAPSHOT_MAGIC, SNAPSHOT_VERSION, SnapshotMetadata, SnapshotWriteStats,
    load_snapshot, load_snapshot_from_reader, save_snapshot, save_snapshot_to_writer,
};
pub use string_arena::{StringArena, StringRef};
pub use units::{
    SizeUnit, format_bytes_with_unit, format_count, format_iso8601_utc, format_mtime_utc,
    format_signed_bytes_with_unit, now_unix_secs,
};
pub use volume::{DriveKind, FileSystemType, MftEligibility, VolumeInfo};
