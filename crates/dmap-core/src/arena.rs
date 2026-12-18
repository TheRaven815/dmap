use std::ops::{Index, IndexMut};
use std::path::PathBuf;

use crate::error::Result;
use crate::ext::{ExtId, ExtInterner};
use crate::node::{Node, NodeFlags, NodeId, NodeInput};
use crate::string_arena::StringArena;

/// Average filename byte length used to pre-size the [`StringArena`] when `expected_nodes` is given.
const AVG_NAME_BYTES_ESTIMATE: usize = 24;

/// Detailed memory usage breakdown for a [`TreeArena`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArenaMemoryStats {
    pub node_count: usize,
    pub nodes_bytes: usize,
    pub child_order_bytes: usize,
    pub string_arena_bytes: usize,
    pub extensions_bytes: usize,
    pub total_bytes: usize,
    pub bytes_per_node: f64,
}

/// Flat, arena-backed filesystem tree designed for millions of nodes with minimal RAM
/// and single-shot deallocation (no recursive `Drop`).
#[derive(Debug, Clone)]
pub struct TreeArena {
    pub(crate) root: NodeId,
    pub(crate) nodes: Vec<Node>,
    pub(crate) child_order: Vec<NodeId>,
    pub(crate) names: StringArena,
    pub(crate) extensions: ExtInterner,
    pub(crate) path_separator: char,
}

impl Default for TreeArena {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeArena {
    /// Creates an empty [`TreeArena`] using the current platform's path separator.
    pub fn new() -> Self {
        Self {
            root: NodeId::NONE,
            nodes: Vec::new(),
            child_order: Vec::new(),
            names: StringArena::new(),
            extensions: ExtInterner::new(),
            path_separator: std::path::MAIN_SEPARATOR,
        }
    }

    /// Creates a [`TreeArena`] pre-sized for `expected_nodes` to avoid reallocations.
    pub fn with_capacity(expected_nodes: usize) -> Self {
        Self {
            root: NodeId::NONE,
            nodes: Vec::with_capacity(expected_nodes),
            child_order: Vec::with_capacity(expected_nodes),
            names: StringArena::with_capacity(expected_nodes.saturating_mul(AVG_NAME_BYTES_ESTIMATE)),
            extensions: ExtInterner::new(),
            path_separator: std::path::MAIN_SEPARATOR,
        }
    }

    /// Sets the path separator used by [`Self::write_full_path`] and [`Self::full_path_string`].
    #[inline]
    pub fn set_path_separator(&mut self, sep: char) {
        self.path_separator = sep;
    }

    /// Returns the configured path separator.
    #[inline]
    pub const fn path_separator(&self) -> char {
        self.path_separator
    }

    /// Inserts the root directory node (with `parent = NodeId::NONE`) and records it as the tree root.
    pub fn add_root(&mut self, name: &str, mtime: i64, flags: NodeFlags) -> Result<NodeId> {
        let id = self.add_node_with_ext(
            NodeInput::dir(NodeId::NONE, name, mtime, flags),
            ExtId::NONE,
        )?;
        self.root = id;
        Ok(id)
    }

    /// Inserts a node into the arena, automatically interning its extension if it is a file.
    #[inline]
    pub fn add_node(&mut self, input: NodeInput<'_>) -> Result<NodeId> {
        let ext_id = if input.flags.contains(NodeFlags::DIRECTORY) {
            ExtId::NONE
        } else {
            self.extensions.intern_from_filename(input.name)
        };
        self.add_node_with_ext(input, ext_id)
    }

    /// Inserts a node with an already-resolved [`ExtId`].
    pub fn add_node_with_ext(&mut self, input: NodeInput<'_>, ext_id: ExtId) -> Result<NodeId> {
        let id = NodeId::from_index(self.nodes.len())?;
        let name_ref = self.names.push(input.name)?;

        self.nodes.push(Node {
            logical_size: input.logical_size,
            allocated_size: input.allocated_size,
            mtime: input.mtime,
            parent: input.parent,
            children_start: 0,
            children_len: 0,
            file_count: 0,
            dir_count: 0,
            name_offset: name_ref.offset,
            name_len: name_ref.len,
            ext_id,
            flags: input.flags,
            _reserved: 0,
        });

        Ok(id)
    }

    /// Builds the CSR (Compressed Sparse Row) child adjacency index (`children_start`,
    /// `children_len`, and `child_order`) in $O(N)$ linear time with zero temporary allocations.
    pub fn rebuild_children_index(&mut self) {
        let n = self.nodes.len();
        if n == 0 {
            self.child_order.clear();
            return;
        }

        // Pass 1: reset child spans and count direct children per parent.
        for node in &mut self.nodes {
            node.children_start = 0;
            node.children_len = 0;
        }

        for i in 0..n {
            let parent = self.nodes[i].parent;
            if parent.is_some() {
                let p_idx = parent.index();
                if p_idx < n && p_idx != i {
                    self.nodes[p_idx].children_len += 1;
                }
            }
        }

        // Pass 2: exclusive prefix sum into `children_start`.
        let mut total_edges: u32 = 0;
        for node in &mut self.nodes {
            node.children_start = total_edges;
            total_edges += node.children_len;
        }

        // Pass 3: scatter each child into its parent's slice using `children_start` as a write cursor.
        self.child_order.clear();
        self.child_order.resize(total_edges as usize, NodeId::NONE);

        for i in 0..n {
            let parent = self.nodes[i].parent;
            if parent.is_some() {
                let p_idx = parent.index();
                if p_idx < n && p_idx != i {
                    let write_pos = self.nodes[p_idx].children_start as usize;
                    self.child_order[write_pos] = NodeId(i as u32);
                    self.nodes[p_idx].children_start += 1;
                }
            }
        }

        // Pass 4: rewind `children_start` back to each slice's beginning.
        for node in &mut self.nodes {
            node.children_start -= node.children_len;
        }
    }

    /// Returns the root [`NodeId`], or [`NodeId::NONE`] if unset.
    #[inline]
    pub const fn root(&self) -> NodeId {
        self.root
    }

    /// Sets the root [`NodeId`].
    #[inline]
    pub fn set_root(&mut self, root: NodeId) {
        self.root = root;
    }

    /// Total number of nodes stored in the arena.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if the arena contains no nodes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns a reference to all nodes as a contiguous slice.
    #[inline]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Returns a mutable reference to all nodes as a contiguous slice.
    #[inline]
    pub fn nodes_mut(&mut self) -> &mut [Node] {
        &mut self.nodes
    }

    /// Returns a reference to the node if `id` is in bounds.
    #[inline]
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        if id.is_none() {
            return None;
        }
        self.nodes.get(id.index())
    }

    /// Returns a mutable reference to the node if `id` is in bounds.
    #[inline]
    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        if id.is_none() {
            return None;
        }
        self.nodes.get_mut(id.index())
    }

    /// Returns the UTF-8 entry name of `id` directly from the [`StringArena`].
    #[inline]
    pub fn name(&self, id: NodeId) -> &str {
        let node = &self.nodes[id.index()];
        self.names.get_raw(node.name_offset, node.name_len)
    }

    /// Returns the interned lowercase file extension (without leading `.`) of `id`, if any.
    #[inline]
    pub fn extension(&self, id: NodeId) -> Option<&str> {
        let node = &self.nodes[id.index()];
        self.extensions.resolve(node.ext_id)
    }

    /// Accesses the extension interner.
    #[inline]
    pub fn extensions(&self) -> &ExtInterner {
        &self.extensions
    }

    /// Mutable access to the extension interner.
    #[inline]
    pub fn extensions_mut(&mut self) -> &mut ExtInterner {
        &mut self.extensions
    }

    /// Accesses the backing string arena.
    #[inline]
    pub fn string_arena(&self) -> &StringArena {
        &self.names
    }

    /// Exposes the flat CSR child adjacency array (used by snapshot serialization).
    #[inline]
    pub fn child_order(&self) -> &[NodeId] {
        &self.child_order
    }

    /// Constructs a validated [`TreeArena`] from raw deserialized parts.
    ///
    /// Verifies root bounds, parent/child indices, CSR slice ranges, and UTF-8 name slice boundaries
    /// so corrupt snapshot inputs fail gracefully instead of panicking on later access.
    pub fn from_raw_parts(
        root: NodeId,
        nodes: Vec<Node>,
        child_order: Vec<NodeId>,
        names: StringArena,
        extensions: ExtInterner,
        path_separator: char,
    ) -> Result<Self> {
        let n = nodes.len();
        if n == 0 {
            if root.is_some() {
                return Err(crate::error::DmapError::Snapshot(
                    "snapshot has non-NONE root with zero nodes".into(),
                ));
            }
        } else if root.is_none() || root.index() >= n {
            return Err(crate::error::DmapError::Snapshot(format!(
                "snapshot root {:?} out of bounds for {} nodes",
                root, n
            )));
        }

        let names_str = std::str::from_utf8(names.as_bytes()).map_err(|e| {
            crate::error::DmapError::Snapshot(format!("invalid UTF-8 in names buffer: {e}"))
        })?;
        let names_len = names_str.len();
        let co_len = child_order.len();

        for (idx, node) in nodes.iter().enumerate() {
            if node.parent.is_some() && node.parent.index() >= n {
                return Err(crate::error::DmapError::Snapshot(format!(
                    "node {idx} has out-of-bounds parent {:?}",
                    node.parent
                )));
            }
            if node.children_len > 0 {
                let start = node.children_start as usize;
                let end = start.checked_add(node.children_len as usize).ok_or_else(|| {
                    crate::error::DmapError::Snapshot(format!(
                        "node {idx} child slice overflow"
                    ))
                })?;
                if end > co_len {
                    return Err(crate::error::DmapError::Snapshot(format!(
                        "node {idx} child slice {start}..{end} exceeds child_order len {co_len}"
                    )));
                }
            }
            if node.name_len > 0 {
                let start = node.name_offset as usize;
                let end = start.checked_add(node.name_len as usize).ok_or_else(|| {
                    crate::error::DmapError::Snapshot(format!("node {idx} name slice overflow"))
                })?;
                if end > names_len
                    || !names_str.is_char_boundary(start)
                    || !names_str.is_char_boundary(end)
                {
                    return Err(crate::error::DmapError::Snapshot(format!(
                        "node {idx} name slice {start}..{end} is invalid UTF-8 boundary"
                    )));
                }
            }
        }

        for (idx, &cid) in child_order.iter().enumerate() {
            if cid.is_none() || cid.index() >= n {
                return Err(crate::error::DmapError::Snapshot(format!(
                    "child_order[{idx}] references out-of-bounds node {cid:?}"
                )));
            }
        }

        Ok(Self {
            root,
            nodes,
            child_order,
            names,
            extensions,
            path_separator,
        })
    }

    /// Returns the contiguous slice of direct children for `id` (after [`Self::rebuild_children_index`]).
    #[inline]
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        let node = &self.nodes[id.index()];
        if node.children_len == 0 {
            return &[];
        }
        let start = node.children_start as usize;
        let end = start + node.children_len as usize;
        &self.child_order[start..end]
    }

    /// Returns a mutable slice of direct children for `id` (e.g. for in-place sorting by size).
    #[inline]
    pub fn children_mut(&mut self, id: NodeId) -> &mut [NodeId] {
        let node = &self.nodes[id.index()];
        if node.children_len == 0 {
            return &mut [];
        }
        let start = node.children_start as usize;
        let end = start + node.children_len as usize;
        &mut self.child_order[start..end]
    }

    /// Reconstructs the full path for `id` on-demand into a reusable `String` buffer.
    pub fn write_full_path(&self, id: NodeId, out: &mut String) {
        out.clear();
        if id.is_none() || id.index() >= self.nodes.len() {
            return;
        }

        // Walk parent pointers up to root with a hard cycle bound.
        let mut chain: Vec<NodeId> = Vec::with_capacity(16);
        let mut current = id;
        let max_depth = self.nodes.len();
        while current.is_some() && current.index() < self.nodes.len() && chain.len() < max_depth {
            chain.push(current);
            let parent = self.nodes[current.index()].parent;
            if parent == current {
                break;
            }
            current = parent;
        }

        for (step, &node_id) in chain.iter().rev().enumerate() {
            let segment = self.name(node_id);
            if step > 0 && !out.is_empty() && !out.ends_with(['\\', '/']) {
                out.push(self.path_separator);
            }
            out.push_str(segment);
        }
    }

    /// Reconstructs the full path for `id` on-demand as a `String`.
    pub fn full_path_string(&self, id: NodeId) -> String {
        let mut out = String::with_capacity(128);
        self.write_full_path(id, &mut out);
        out
    }

    /// Reconstructs the full path for `id` on-demand as a [`PathBuf`].
    pub fn full_path(&self, id: NodeId) -> PathBuf {
        PathBuf::from(self.full_path_string(id))
    }

    /// Clears all arena data in one shot without recursive dropping, retaining allocated capacity
    /// for fast reuse across rescans.
    pub fn clear(&mut self) {
        self.root = NodeId::NONE;
        self.nodes.clear();
        self.child_order.clear();
        self.names.clear();
        self.extensions.clear();
    }

    /// Shrinks backing buffers to free unused capacity back to the allocator.
    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.child_order.shrink_to_fit();
    }

    /// Computes exact heap memory usage of this arena's backing buffers.
    pub fn memory_stats(&self) -> ArenaMemoryStats {
        let nodes_bytes = self.nodes.capacity() * std::mem::size_of::<Node>();
        let child_order_bytes = self.child_order.capacity() * std::mem::size_of::<NodeId>();
        let string_arena_bytes = self.names.capacity_bytes();
        let extensions_bytes = self.extensions.memory_bytes();
        let total_bytes = nodes_bytes + child_order_bytes + string_arena_bytes + extensions_bytes;
        let node_count = self.nodes.len();
        let bytes_per_node = if node_count > 0 {
            total_bytes as f64 / node_count as f64
        } else {
            0.0
        };

        ArenaMemoryStats {
            node_count,
            nodes_bytes,
            child_order_bytes,
            string_arena_bytes,
            extensions_bytes,
            total_bytes,
            bytes_per_node,
        }
    }
}

impl Index<NodeId> for TreeArena {
    type Output = Node;

    #[inline]
    fn index(&self, id: NodeId) -> &Self::Output {
        &self.nodes[id.index()]
    }
}

impl IndexMut<NodeId> for TreeArena {
    #[inline]
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output {
        &mut self.nodes[id.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_csr_and_reconstructs_windows_paths() {
        let mut arena = TreeArena::with_capacity(8);
        arena.set_path_separator('\\');

        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let users = arena
            .add_node(NodeInput::dir(root, "Users", 100, NodeFlags::empty()))
            .unwrap();
        let alice = arena
            .add_node(NodeInput::dir(users, "Alice", 200, NodeFlags::empty()))
            .unwrap();
        let doc = arena
            .add_node(NodeInput::file(
                alice,
                "Rapor_2026.PDF",
                4_096,
                4_096,
                300,
                NodeFlags::empty(),
            ))
            .unwrap();
        let dotfile = arena
            .add_node(NodeInput::file(
                alice,
                ".gitignore",
                128,
                4_096,
                301,
                NodeFlags::HIDDEN,
            ))
            .unwrap();

        arena.rebuild_children_index();

        assert_eq!(arena.root(), root);
        assert_eq!(arena.children(root), &[users]);
        assert_eq!(arena.children(users), &[alice]);
        assert_eq!(arena.children(alice), &[doc, dotfile]);
        assert_eq!(arena.children(doc), &[]);

        assert_eq!(arena.name(doc), "Rapor_2026.PDF");
        assert_eq!(arena.extension(doc), Some("pdf"));
        assert_eq!(arena.extension(dotfile), None);
        assert_eq!(arena.extension(alice), None);

        assert_eq!(arena.full_path_string(root), "C:\\");
        assert_eq!(arena.full_path_string(users), "C:\\Users");
        assert_eq!(arena.full_path_string(doc), "C:\\Users\\Alice\\Rapor_2026.PDF");
        assert_eq!(arena.full_path_string(dotfile), "C:\\Users\\Alice\\.gitignore");
    }

    #[test]
    fn reconstructs_unix_and_subfolder_paths() {
        let mut unix_arena = TreeArena::new();
        unix_arena.set_path_separator('/');
        let root = unix_arena.add_root("/", 0, NodeFlags::empty()).unwrap();
        let usr = unix_arena
            .add_node(NodeInput::dir(root, "usr", 0, NodeFlags::empty()))
            .unwrap();
        let bin = unix_arena
            .add_node(NodeInput::file(usr, "rustc", 10, 4096, 0, NodeFlags::empty()))
            .unwrap();
        assert_eq!(unix_arena.full_path_string(root), "/");
        assert_eq!(unix_arena.full_path_string(usr), "/usr");
        assert_eq!(unix_arena.full_path_string(bin), "/usr/rustc");

        let mut sub_arena = TreeArena::new();
        sub_arena.set_path_separator('\\');
        let sub_root = sub_arena
            .add_root("C:\\Projects\\dmap", 0, NodeFlags::empty())
            .unwrap();
        let src = sub_arena
            .add_node(NodeInput::dir(sub_root, "src", 0, NodeFlags::empty()))
            .unwrap();
        let main_rs = sub_arena
            .add_node(NodeInput::file(
                src,
                "main.rs",
                500,
                4096,
                0,
                NodeFlags::empty(),
            ))
            .unwrap();
        assert_eq!(
            sub_arena.full_path_string(main_rs),
            "C:\\Projects\\dmap\\src\\main.rs"
        );
    }

    #[test]
    fn handles_out_of_order_insertion_in_csr() {
        let mut arena = TreeArena::new();
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        // Add child referencing future parent NodeId(2), then add parent at NodeId(2).
        let child = arena
            .add_node(NodeInput::file(
                NodeId(2),
                "late_parent.bin",
                100,
                4096,
                0,
                NodeFlags::empty(),
            ))
            .unwrap();
        let parent = arena
            .add_node(NodeInput::dir(root, "Deferred", 0, NodeFlags::empty()))
            .unwrap();
        assert_eq!(parent, NodeId(2));

        arena.rebuild_children_index();
        assert_eq!(arena.children(root), &[parent]);
        assert_eq!(arena.children(parent), &[child]);
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            arena.full_path_string(child),
            format!("C:\\Deferred{sep}late_parent.bin")
        );
    }
}
