//! Compact, compressed binary snapshot format (`.dmap`) for saving and reopening scan trees
//! instantaneously and powering Snapshot Diff comparisons.
//!
//! # Binary Layout (Version 1)
//! - Uncompressed header (16 bytes):
//!   - `[0..8]`   Magic: `b"DMAPSNAP"`
//!   - `[8..12]`  Format version: `u32` LE (`1`)
//!   - `[12..16]` Compression flags: `u32` LE (`1` = zlib/deflate)
//! - Zlib-compressed payload:
//!   - `meta_len: u32` LE + UTF-8 JSON [`SnapshotMetadata`]
//!   - `root_id: u32` LE
//!   - `path_separator: u32` LE (Unicode scalar value)
//!   - `node_count: u32` LE
//!   - `child_order_len: u32` LE
//!   - `names_len: u32` LE
//!   - `ext_count: u32` LE (excluding `ExtId::NONE`)
//!   - `nodes`: `node_count` × 56-byte portable little-endian records
//!   - `child_order`: `child_order_len` × `u32` LE
//!   - `names`: `names_len` raw UTF-8 bytes
//!   - `extensions`: `ext_count` × (`len: u16` LE + UTF-8 bytes)

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};

use crate::aggregate::{ExtStat, SizeMetric};
use crate::arena::TreeArena;
use crate::error::{DmapError, Result};
use crate::ext::{ExtId, ExtInterner};
use crate::node::{Node, NodeFlags, NodeId};
use crate::string_arena::StringArena;
use crate::volume::VolumeInfo;

/// 8-byte magic header identifying a `.dmap` binary snapshot file.
pub const SNAPSHOT_MAGIC: &[u8; 8] = b"DMAPSNAP";
/// Current binary snapshot format version.
pub const SNAPSHOT_VERSION: u32 = 1;
/// Compression flag indicating zlib compression.
const COMPRESSION_ZLIB: u32 = 1;
/// Sanity upper bound on metadata JSON size (16 MiB).
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;

/// Metadata stored inside a `.dmap` snapshot header.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotMetadata {
    pub target_path: String,
    pub created_at_utc: i64,
    pub engine_used: String,
    pub dmap_version: String,
    pub total_logical_bytes: u64,
    pub total_allocated_bytes: u64,
    pub total_files: u64,
    pub total_dirs: u64,
    pub hard_link_duplicates: u64,
    pub access_denied_count: u64,
    pub volume: Option<VolumeInfo>,
}

/// Statistics returned after writing a `.dmap` snapshot.
#[derive(Debug, Clone, Copy, Default)]
pub struct SnapshotWriteStats {
    pub node_count: usize,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
}

impl SnapshotWriteStats {
    /// Compression ratio (`uncompressed / compressed`).
    pub fn compression_ratio(&self) -> f64 {
        if self.compressed_bytes == 0 {
            1.0
        } else {
            self.uncompressed_bytes as f64 / self.compressed_bytes as f64
        }
    }
}

/// A fully validated `.dmap` snapshot restored into memory.
#[derive(Debug, Clone)]
pub struct LoadedSnapshot {
    pub metadata: SnapshotMetadata,
    pub arena: TreeArena,
    pub ext_stats: Vec<ExtStat>,
}

/// Saves `arena` and `metadata` to `path` as a compressed `.dmap` snapshot file.
///
/// Writes atomically via a sibling `.tmp` file when possible so interrupted writes never corrupt
/// an existing snapshot.
pub fn save_snapshot(
    path: &Path,
    arena: &TreeArena,
    metadata: &SnapshotMetadata,
) -> Result<SnapshotWriteStats> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| DmapError::io(parent, e))?;
    }

    let tmp_path = path.with_extension("dmap.tmp");
    let write_res = (|| -> Result<SnapshotWriteStats> {
        let file = File::create(&tmp_path).map_err(|e| DmapError::io(&tmp_path, e))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        let stats = save_snapshot_to_writer(arena, metadata, &mut writer)?;
        writer.flush().map_err(|e| DmapError::io(&tmp_path, e))?;
        Ok(stats)
    })();

    match write_res {
        Ok(mut stats) => {
            // Atomically swap temp file into place (on Windows remove target if rename fails).
            if let Err(err) = std::fs::rename(&tmp_path, path) {
                if path.exists() {
                    let _ = std::fs::remove_file(path);
                    std::fs::rename(&tmp_path, path).map_err(|_| DmapError::io(path, err))?;
                } else {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(DmapError::io(path, err));
                }
            }
            if let Ok(md) = std::fs::metadata(path) {
                stats.compressed_bytes = md.len();
            }
            Ok(stats)
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
    }
}

/// Serializes a compressed `.dmap` snapshot into any [`Write`] sink.
pub fn save_snapshot_to_writer<W: Write>(
    arena: &TreeArena,
    metadata: &SnapshotMetadata,
    writer: &mut W,
) -> Result<SnapshotWriteStats> {
    writer
        .write_all(SNAPSHOT_MAGIC)
        .map_err(|e| DmapError::Snapshot(e.to_string()))?;
    write_u32(writer, SNAPSHOT_VERSION)?;
    write_u32(writer, COMPRESSION_ZLIB)?;

    let meta_json = serde_json::to_vec(metadata)
        .map_err(|e| DmapError::Snapshot(format!("failed to serialize metadata: {e}")))?;
    if meta_json.len() > MAX_METADATA_BYTES {
        return Err(DmapError::Snapshot("snapshot metadata exceeds 16 MiB limit".into()));
    }

    let nodes = arena.nodes();
    let child_order = arena.child_order();
    let names_bytes = arena.string_arena().as_bytes();
    let ext_entries = arena.extensions().entries();
    let ext_count = ext_entries.len().saturating_sub(1);

    let mut encoder = ZlibEncoder::new(CountingWriter::new(writer), Compression::fast());

    write_u32(&mut encoder, meta_json.len() as u32)?;
    encoder
        .write_all(&meta_json)
        .map_err(|e| DmapError::Snapshot(e.to_string()))?;

    write_u32(&mut encoder, arena.root().0)?;
    write_u32(&mut encoder, arena.path_separator() as u32)?;
    write_u32(&mut encoder, nodes.len() as u32)?;
    write_u32(&mut encoder, child_order.len() as u32)?;
    write_u32(&mut encoder, names_bytes.len() as u32)?;
    write_u32(&mut encoder, ext_count as u32)?;

    let mut node_buf = [0u8; 56];
    for node in nodes {
        encode_node(node, &mut node_buf);
        encoder
            .write_all(&node_buf)
            .map_err(|e| DmapError::Snapshot(e.to_string()))?;
    }

    for &cid in child_order {
        write_u32(&mut encoder, cid.0)?;
    }

    encoder
        .write_all(names_bytes)
        .map_err(|e| DmapError::Snapshot(e.to_string()))?;

    for ext in ext_entries.iter().skip(1) {
        let bytes = ext.as_bytes();
        let len = u16::try_from(bytes.len())
            .map_err(|_| DmapError::Snapshot("extension length exceeds u16::MAX".into()))?;
        encoder
            .write_all(&len.to_le_bytes())
            .map_err(|e| DmapError::Snapshot(e.to_string()))?;
        encoder
            .write_all(bytes)
            .map_err(|e| DmapError::Snapshot(e.to_string()))?;
    }

    let uncompressed_bytes = encoder.total_in();
    let counting = encoder
        .finish()
        .map_err(|e| DmapError::Snapshot(format!("compression finalize failed: {e}")))?;

    Ok(SnapshotWriteStats {
        node_count: nodes.len(),
        uncompressed_bytes,
        compressed_bytes: counting.written + 16,
    })
}

/// Loads and validates a `.dmap` snapshot file from disk.
pub fn load_snapshot(path: &Path) -> Result<LoadedSnapshot> {
    let file = File::open(path).map_err(|e| DmapError::io(path, e))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    load_snapshot_from_reader(&mut reader)
}

/// Deserializes and validates a `.dmap` snapshot from any [`Read`] source.
pub fn load_snapshot_from_reader<R: Read>(reader: &mut R) -> Result<LoadedSnapshot> {
    let mut magic = [0u8; 8];
    reader
        .read_exact(&mut magic)
        .map_err(|e| DmapError::Snapshot(format!("failed to read snapshot header: {e}")))?;
    if &magic != SNAPSHOT_MAGIC {
        return Err(DmapError::Snapshot(
            "invalid snapshot file (unrecognized magic bytes)".into(),
        ));
    }

    let version = read_u32(reader)?;
    if version != SNAPSHOT_VERSION {
        return Err(DmapError::Snapshot(format!(
            "unsupported snapshot format version {version} (expected {SNAPSHOT_VERSION})"
        )));
    }

    let compression = read_u32(reader)?;
    if compression != COMPRESSION_ZLIB {
        return Err(DmapError::Snapshot(format!(
            "unsupported snapshot compression mode {compression}"
        )));
    }

    let mut dec = ZlibDecoder::new(reader);

    let meta_len = read_u32(&mut dec)? as usize;
    if meta_len > MAX_METADATA_BYTES {
        return Err(DmapError::Snapshot(
            "corrupt snapshot: metadata length exceeds safety limit".into(),
        ));
    }
    let mut meta_bytes = vec![0u8; meta_len];
    dec.read_exact(&mut meta_bytes)
        .map_err(|e| DmapError::Snapshot(format!("truncated snapshot metadata: {e}")))?;
    let metadata: SnapshotMetadata = serde_json::from_slice(&meta_bytes)
        .map_err(|e| DmapError::Snapshot(format!("invalid snapshot metadata JSON: {e}")))?;

    let root = NodeId(read_u32(&mut dec)?);
    let sep_raw = read_u32(&mut dec)?;
    let path_separator = char::from_u32(sep_raw).unwrap_or(std::path::MAIN_SEPARATOR);
    let node_count = read_u32(&mut dec)? as usize;
    let child_order_len = read_u32(&mut dec)? as usize;
    let names_len = read_u32(&mut dec)? as usize;
    let ext_count = read_u32(&mut dec)? as usize;

    let mut nodes = Vec::with_capacity(node_count);
    let mut node_buf = [0u8; 56];
    for _ in 0..node_count {
        dec.read_exact(&mut node_buf)
            .map_err(|e| DmapError::Snapshot(format!("truncated node table: {e}")))?;
        nodes.push(decode_node(&node_buf));
    }

    let mut child_order = Vec::with_capacity(child_order_len);
    for _ in 0..child_order_len {
        child_order.push(NodeId(read_u32(&mut dec)?));
    }

    let mut names_bytes = vec![0u8; names_len];
    dec.read_exact(&mut names_bytes)
        .map_err(|e| DmapError::Snapshot(format!("truncated string arena: {e}")))?;
    let names = StringArena::from_utf8_bytes(names_bytes)?;

    let mut ordered_exts = Vec::with_capacity(ext_count);
    for _ in 0..ext_count {
        let len = read_u16(&mut dec)? as usize;
        let mut sbuf = vec![0u8; len];
        dec.read_exact(&mut sbuf)
            .map_err(|e| DmapError::Snapshot(format!("truncated extension table: {e}")))?;
        let s = String::from_utf8(sbuf)
            .map_err(|e| DmapError::Snapshot(format!("invalid UTF-8 extension: {e}")))?;
        ordered_exts.push(s);
    }
    let extensions = ExtInterner::from_ordered_entries(ordered_exts);

    let arena = TreeArena::from_raw_parts(
        root,
        nodes,
        child_order,
        names,
        extensions,
        path_separator,
    )?;
    let ext_stats = arena.recompute_ext_stats(SizeMetric::Allocated);

    Ok(LoadedSnapshot {
        metadata,
        arena,
        ext_stats,
    })
}

fn encode_node(n: &Node, out: &mut [u8; 56]) {
    out[0..8].copy_from_slice(&n.logical_size.to_le_bytes());
    out[8..16].copy_from_slice(&n.allocated_size.to_le_bytes());
    out[16..24].copy_from_slice(&n.mtime.to_le_bytes());
    out[24..28].copy_from_slice(&n.parent.0.to_le_bytes());
    out[28..32].copy_from_slice(&n.children_start.to_le_bytes());
    out[32..36].copy_from_slice(&n.children_len.to_le_bytes());
    out[36..40].copy_from_slice(&n.file_count.to_le_bytes());
    out[40..44].copy_from_slice(&n.dir_count.to_le_bytes());
    out[44..48].copy_from_slice(&n.name_offset.to_le_bytes());
    out[48..50].copy_from_slice(&n.name_len.to_le_bytes());
    out[50..52].copy_from_slice(&n.ext_id.0.to_le_bytes());
    out[52..54].copy_from_slice(&n.flags.bits().to_le_bytes());
    out[54..56].copy_from_slice(&n._reserved.to_le_bytes());
}

fn decode_node(b: &[u8; 56]) -> Node {
    Node {
        logical_size: u64::from_le_bytes(b[0..8].try_into().unwrap()),
        allocated_size: u64::from_le_bytes(b[8..16].try_into().unwrap()),
        mtime: i64::from_le_bytes(b[16..24].try_into().unwrap()),
        parent: NodeId(u32::from_le_bytes(b[24..28].try_into().unwrap())),
        children_start: u32::from_le_bytes(b[28..32].try_into().unwrap()),
        children_len: u32::from_le_bytes(b[32..36].try_into().unwrap()),
        file_count: u32::from_le_bytes(b[36..40].try_into().unwrap()),
        dir_count: u32::from_le_bytes(b[40..44].try_into().unwrap()),
        name_offset: u32::from_le_bytes(b[44..48].try_into().unwrap()),
        name_len: u16::from_le_bytes(b[48..50].try_into().unwrap()),
        ext_id: ExtId(u16::from_le_bytes(b[50..52].try_into().unwrap())),
        flags: NodeFlags::from_bits_truncate(u16::from_le_bytes(b[52..54].try_into().unwrap())),
        _reserved: u16::from_le_bytes(b[54..56].try_into().unwrap()),
    }
}

fn write_u32<W: Write>(writer: &mut W, val: u32) -> Result<()> {
    writer
        .write_all(&val.to_le_bytes())
        .map_err(|e| DmapError::Snapshot(e.to_string()))
}

fn read_u32<R: Read>(reader: &mut R) -> Result<u32> {
    let mut b = [0u8; 4];
    reader
        .read_exact(&mut b)
        .map_err(|e| DmapError::Snapshot(format!("unexpected EOF reading u32: {e}")))?;
    Ok(u32::from_le_bytes(b))
}

fn read_u16<R: Read>(reader: &mut R) -> Result<u16> {
    let mut b = [0u8; 2];
    reader
        .read_exact(&mut b)
        .map_err(|e| DmapError::Snapshot(format!("unexpected EOF reading u16: {e}")))?;
    Ok(u16::from_le_bytes(b))
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeInput;
    use std::io::Cursor;

    #[test]
    fn round_trips_snapshot_bit_for_bit() {
        let mut arena = TreeArena::new();
        arena.set_path_separator('\\');
        let root = arena.add_root("C:\\", 1_700_000_000, NodeFlags::DIRECTORY).unwrap();
        let dir = arena
            .add_node(NodeInput::dir(root, "Belgeler_ığüşöç", 1_700_000_100, NodeFlags::DIRECTORY))
            .unwrap();
        let file = arena
            .add_node(NodeInput::file(
                dir,
                "video.MP4",
                50_000_000,
                50_003_968,
                1_700_000_200,
                NodeFlags::COMPRESSED,
            ))
            .unwrap();
        arena.rebuild_children_index();
        let agg = arena.aggregate(SizeMetric::Allocated);

        let meta = SnapshotMetadata {
            target_path: "C:\\".into(),
            created_at_utc: 1_710_000_000,
            engine_used: "NTFS $MFT Raw".into(),
            dmap_version: "0.1.0".into(),
            total_logical_bytes: agg.total_logical_bytes,
            total_allocated_bytes: agg.total_allocated_bytes,
            total_files: agg.total_files,
            total_dirs: agg.total_dirs,
            ..SnapshotMetadata::default()
        };

        let mut buf = Vec::new();
        let stats = save_snapshot_to_writer(&arena, &meta, &mut buf).unwrap();
        assert_eq!(stats.node_count, 3);
        assert!(stats.compressed_bytes > 16);

        let loaded = load_snapshot_from_reader(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(loaded.metadata.target_path, "C:\\");
        assert_eq!(loaded.arena.len(), arena.len());
        assert_eq!(loaded.arena.nodes(), arena.nodes());
        assert_eq!(loaded.arena.child_order(), arena.child_order());
        assert_eq!(loaded.arena.full_path_string(file), "C:\\Belgeler_ığüşöç\\video.MP4");
        assert_eq!(loaded.arena.extension(file), Some("mp4"));
        assert_eq!(loaded.ext_stats.len(), 1);
        assert_eq!(loaded.ext_stats[0].allocated_size, 50_003_968);
    }

    #[test]
    fn rejects_corrupt_magic_and_truncated_stream() {
        let err = load_snapshot_from_reader(&mut Cursor::new(b"NOTDMAP!")).unwrap_err();
        assert!(matches!(err, DmapError::Snapshot(_)));

        let mut bad = Vec::new();
        bad.extend_from_slice(SNAPSHOT_MAGIC);
        bad.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        bad.extend_from_slice(&COMPRESSION_ZLIB.to_le_bytes());
        bad.extend_from_slice(&[0x01, 0x02]);
        let err2 = load_snapshot_from_reader(&mut Cursor::new(bad)).unwrap_err();
        assert!(matches!(err2, DmapError::Snapshot(_)));
    }
}
