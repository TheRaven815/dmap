use bitflags::bitflags;

use crate::error::{DmapError, Result};
use crate::ext::ExtId;

/// Compact 32-bit index into [`crate::TreeArena`], supporting up to ~4.29 billion nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct NodeId(pub u32);

impl NodeId {
    /// Sentinel value representing the absence of a node (e.g. parent of root).
    pub const NONE: Self = Self(u32::MAX);

    /// Returns `true` if this handle is [`NodeId::NONE`].
    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    /// Returns `true` if this handle references a node.
    #[inline]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    /// Returns the raw index as `usize`.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Converts a `usize` index to [`NodeId`], failing if it collides with [`NodeId::NONE`] or overflows `u32`.
    #[inline]
    pub fn from_index(index: usize) -> Result<Self> {
        if index >= u32::MAX as usize {
            return Err(DmapError::ArenaCapacityExceeded {
                kind: "node",
                limit: (u32::MAX - 1) as usize,
            });
        }
        Ok(Self(index as u32))
    }
}

impl Default for NodeId {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

bitflags! {
    /// Compact 16-bit attribute flags for a filesystem node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    #[repr(transparent)]
    pub struct NodeFlags: u16 {
        /// Entry is a directory.
        const DIRECTORY         = 1 << 0;
        /// Hidden attribute is set.
        const HIDDEN            = 1 << 1;
        /// OS system attribute is set.
        const SYSTEM            = 1 << 2;
        /// Stored with filesystem-level compression (e.g. NTFS/WOF).
        const COMPRESSED        = 1 << 3;
        /// Sparse file whose allocated size may be smaller than logical size.
        const SPARSE            = 1 << 4;
        /// Symlink, junction, mount point, or other reparse point.
        const REPARSE_POINT     = 1 << 5;
        /// Secondary hard link duplicate (excluded from allocated disk total to prevent double counting).
        const HARD_LINK_DUP     = 1 << 6;
        /// Reading this entry or its directory contents failed with access denied.
        const ACCESS_DENIED     = 1 << 7;
        /// Cloud placeholder / offline file (e.g. OneDrive Files On-Demand).
        const CLOUD_PLACEHOLDER = 1 << 8;
        /// Synthetic/virtual node (e.g. `[Free Space]`, `[Unknown / System]`, `[NTFS Metadata]`).
        const VIRTUAL           = 1 << 9;
        /// Soft-deleted tombstone pending incremental refresh or cleanup.
        const DELETED           = 1 << 10;
    }
}

/// Cache-friendly, 56-byte flat representation of a file or directory node.
///
/// Uses `NodeId(u32)` indices, CSR child range offsets (`children_start`, `children_len`),
/// a `StringArena` slice (`name_offset`, `name_len`), and an interned `ExtId(u16)`.
/// Contains no heap pointers and requires no destructor (`!needs_drop::<Node>()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Node {
    /// Logical byte size (for directories: aggregated subtree sum).
    pub logical_size: u64,
    /// Actual allocated byte size on disk (cluster-aligned / compressed; subtree sum for directories).
    pub allocated_size: u64,
    /// Last modification time as Unix epoch seconds (0 if unavailable).
    pub mtime: i64,
    /// Parent directory node, or [`NodeId::NONE`] for the root.
    pub parent: NodeId,
    /// Start index in `TreeArena::child_order` (valid after CSR index build).
    pub children_start: u32,
    /// Number of direct children in `TreeArena::child_order`.
    pub children_len: u32,
    /// Aggregated number of files in this subtree (0 for individual files).
    pub file_count: u32,
    /// Aggregated number of subdirectories in this subtree (0 for individual files).
    pub dir_count: u32,
    /// Byte offset of this entry's UTF-8 name inside `StringArena`.
    pub name_offset: u32,
    /// Byte length of this entry's UTF-8 name inside `StringArena`.
    pub name_len: u16,
    /// Interned lowercase extension ID ([`ExtId::NONE`] for directories or extensionless files).
    pub ext_id: ExtId,
    /// Bitflags describing entry kind and OS metadata.
    pub flags: NodeFlags,
    /// Explicit alignment padding reserved for future metadata without changing struct size.
    pub _reserved: u16,
}

const _: () = assert!(std::mem::size_of::<Node>() == 56);
const _: () = assert!(std::mem::align_of::<Node>() == 8);
const _: () = assert!(!std::mem::needs_drop::<Node>());

impl Node {
    /// Returns `true` if this node represents a directory.
    #[inline]
    pub const fn is_dir(&self) -> bool {
        self.flags.contains(NodeFlags::DIRECTORY)
    }

    /// Returns `true` if this node is a file (not a directory).
    #[inline]
    pub const fn is_file(&self) -> bool {
        !self.is_dir()
    }

    /// Returns `true` if this node is a secondary hard link copy.
    #[inline]
    pub const fn is_hard_link_dup(&self) -> bool {
        self.flags.contains(NodeFlags::HARD_LINK_DUP)
    }

    /// Returns `true` if this node is a synthetic/virtual summary node.
    #[inline]
    pub const fn is_virtual(&self) -> bool {
        self.flags.contains(NodeFlags::VIRTUAL)
    }
}

/// Parameters for inserting a new node into [`crate::TreeArena`].
#[derive(Debug, Clone, Copy)]
pub struct NodeInput<'a> {
    pub parent: NodeId,
    pub name: &'a str,
    pub logical_size: u64,
    pub allocated_size: u64,
    pub mtime: i64,
    pub flags: NodeFlags,
}

impl<'a> NodeInput<'a> {
    /// Convenience constructor for a file node.
    #[inline]
    pub const fn file(
        parent: NodeId,
        name: &'a str,
        logical_size: u64,
        allocated_size: u64,
        mtime: i64,
        flags: NodeFlags,
    ) -> Self {
        Self {
            parent,
            name,
            logical_size,
            allocated_size,
            mtime,
            flags,
        }
    }

    /// Convenience constructor for a directory node.
    #[inline]
    pub const fn dir(parent: NodeId, name: &'a str, mtime: i64, flags: NodeFlags) -> Self {
        Self {
            parent,
            name,
            logical_size: 0,
            allocated_size: 0,
            mtime,
            flags: flags.union(NodeFlags::DIRECTORY),
        }
    }
}
