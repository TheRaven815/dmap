//! CSV and JSON exporters for [`TreeArena`] scan trees (for Excel, BI tools, and automation).

use std::io::Write;

use serde::{Deserialize, Serialize};

use crate::aggregate::{ExtStat, SizeMetric};
use crate::arena::TreeArena;
use crate::error::{DmapError, Result};
use crate::node::{NodeFlags, NodeId};
use crate::units::format_iso8601_utc;

/// Metadata embedded in JSON exports (and optionally referenced alongside CSV exports).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExportMetadata {
    pub target_path: String,
    pub engine_used: String,
    pub exported_at_utc: String,
    pub total_allocated_bytes: u64,
    pub total_logical_bytes: u64,
    pub total_files: u64,
    pub total_dirs: u64,
    pub hard_link_duplicates: u64,
    pub access_denied_count: u64,
}

/// Options controlling which nodes and fields are written by [`export_csv`] / [`export_json`].
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Subtree root to export (defaults to `arena.root()` when `NodeId::NONE`).
    pub root: NodeId,
    /// Optional maximum depth relative to `root` (`None` = unlimited).
    pub max_depth: Option<usize>,
    /// Include file entries (default: `true`).
    pub include_files: bool,
    /// Include directory entries (default: `true`).
    pub include_dirs: bool,
    /// Include synthetic virtual nodes such as `[Free Space]` (default: `false`).
    pub include_virtual: bool,
    /// Size metric used for parent-share percentage calculation.
    pub metric: SizeMetric,
    /// Emit UTF-8 BOM at the beginning of CSV output so Excel opens Unicode paths cleanly.
    pub csv_utf8_bom: bool,
    /// Optional maximum entry limit (`None` = export all matching nodes).
    pub limit: Option<usize>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            root: NodeId::NONE,
            max_depth: None,
            include_files: true,
            include_dirs: true,
            include_virtual: false,
            metric: SizeMetric::Allocated,
            csv_utf8_bom: true,
            limit: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonExportDocument<'a> {
    format_version: u32,
    metadata: &'a ExportMetadata,
    extensions: Vec<JsonExtEntry>,
    entries: Vec<JsonNodeEntry>,
}

#[derive(Debug, Serialize)]
struct JsonExtEntry {
    extension: String,
    allocated_bytes: u64,
    logical_bytes: u64,
    file_count: u64,
    percentage: f64,
}

#[derive(Debug, Serialize)]
struct JsonNodeEntry {
    path: String,
    name: String,
    kind: &'static str,
    extension: String,
    depth: usize,
    allocated_bytes: u64,
    logical_bytes: u64,
    percent_of_parent: f64,
    files: u32,
    dirs: u32,
    modified_utc: String,
    flags: String,
}

/// Streams a [`TreeArena`] subtree to `writer` in RFC 4180 CSV format.
///
/// Returns the number of data rows written (excluding the header line).
pub fn export_csv<W: Write>(
    arena: &TreeArena,
    opts: &ExportOptions,
    mut writer: W,
) -> Result<usize> {
    if opts.csv_utf8_bom {
        writer
            .write_all(&[0xEF, 0xBB, 0xBF])
            .map_err(|e| DmapError::Export(e.to_string()))?;
    }

    writeln!(
        writer,
        "Path,Name,Type,Extension,Depth,AllocatedBytes,LogicalBytes,PercentOfParent,Files,Dirs,ModifiedUtc,Flags"
    )
    .map_err(|e| DmapError::Export(e.to_string()))?;

    let root = resolve_export_root(arena, opts.root)?;
    if root.is_none() {
        return Ok(0);
    }

    let mut path_buf = String::with_capacity(256);
    let mut rows_written = 0usize;

    // Iterative pre-order traversal preserving directory child sort order.
    let mut stack: Vec<(NodeId, usize, u64)> = vec![(root, 0, 0)];
    while let Some((id, depth, parent_bytes)) = stack.pop() {
        if let Some(limit) = opts.limit
            && rows_written >= limit
        {
            break;
        }
        let node = &arena[id];
        if node.flags.contains(NodeFlags::DELETED) {
            continue;
        }
        if !opts.include_virtual && node.is_virtual() {
            continue;
        }

        let include_row = (node.is_dir() && opts.include_dirs)
            || (!node.is_dir() && opts.include_files);

        if include_row {
            arena.write_full_path(id, &mut path_buf);
            let name = arena.name(id);
            let kind = if node.is_virtual() {
                "virtual"
            } else if node.is_dir() {
                "dir"
            } else {
                "file"
            };
            let ext = arena.extension(id).unwrap_or("");
            let pct = compute_pct(opts.metric.node_size(node), parent_bytes, depth == 0);
            let modified = format_iso8601_utc(node.mtime);
            let flags = format_flags_compact(node.flags);

            write_csv_field(&mut writer, &path_buf)?;
            writer.write_all(b",").map_err(|e| DmapError::Export(e.to_string()))?;
            write_csv_field(&mut writer, name)?;
            writeln!(
                writer,
                ",{kind},{},{depth},{},{},{pct:.2},{},{},{modified},{flags}",
                csv_escape_inline(ext),
                node.allocated_size,
                node.logical_size,
                node.file_count,
                node.dir_count,
            )
            .map_err(|e| DmapError::Export(e.to_string()))?;

            rows_written += 1;
        }

        if node.is_dir() && opts.max_depth.is_none_or(|max_d| depth < max_d) {
            let cur_bytes = opts.metric.node_size(node);
            let children = arena.children(id);
            for &child in children.iter().rev() {
                stack.push((child, depth + 1, cur_bytes));
            }
        }
    }

    writer.flush().map_err(|e| DmapError::Export(e.to_string()))?;
    Ok(rows_written)
}

/// Exports a [`TreeArena`] subtree, metadata, and extension breakdown as pretty-printed JSON.
///
/// Returns the number of node entries serialized.
pub fn export_json<W: Write>(
    arena: &TreeArena,
    metadata: &ExportMetadata,
    ext_stats: &[ExtStat],
    opts: &ExportOptions,
    mut writer: W,
) -> Result<usize> {
    let root = resolve_export_root(arena, opts.root)?;
    let mut entries = Vec::new();
    let mut path_buf = String::with_capacity(256);

    if root.is_some() {
        let mut stack: Vec<(NodeId, usize, u64)> = vec![(root, 0, 0)];
        while let Some((id, depth, parent_bytes)) = stack.pop() {
            if let Some(limit) = opts.limit
                && entries.len() >= limit
            {
                break;
            }
            let node = &arena[id];
            if node.flags.contains(NodeFlags::DELETED) {
                continue;
            }
            if !opts.include_virtual && node.is_virtual() {
                continue;
            }

            let include_row = (node.is_dir() && opts.include_dirs)
                || (!node.is_dir() && opts.include_files);

            if include_row {
                arena.write_full_path(id, &mut path_buf);
                let kind = if node.is_virtual() {
                    "virtual"
                } else if node.is_dir() {
                    "dir"
                } else {
                    "file"
                };
                entries.push(JsonNodeEntry {
                    path: path_buf.clone(),
                    name: arena.name(id).to_string(),
                    kind,
                    extension: arena.extension(id).unwrap_or("").to_string(),
                    depth,
                    allocated_bytes: node.allocated_size,
                    logical_bytes: node.logical_size,
                    percent_of_parent: (compute_pct(
                        opts.metric.node_size(node),
                        parent_bytes,
                        depth == 0,
                    ) * 100.0)
                        .round()
                        / 100.0,
                    files: node.file_count,
                    dirs: node.dir_count,
                    modified_utc: format_iso8601_utc(node.mtime),
                    flags: format_flags_compact(node.flags),
                });
            }

            if node.is_dir() && opts.max_depth.is_none_or(|max_d| depth < max_d) {
                let cur_bytes = opts.metric.node_size(node);
                for &child in arena.children(id).iter().rev() {
                    stack.push((child, depth + 1, cur_bytes));
                }
            }
        }
    }

    let extensions: Vec<JsonExtEntry> = ext_stats
        .iter()
        .map(|s| JsonExtEntry {
            extension: arena
                .extensions()
                .resolve(s.ext_id)
                .map(|e| format!(".{e}"))
                .unwrap_or_else(|| "<none>".to_string()),
            allocated_bytes: s.allocated_size,
            logical_bytes: s.logical_size,
            file_count: s.file_count,
            percentage: (s.percentage * 100.0).round() / 100.0,
        })
        .collect();

    let count = entries.len();
    let doc = JsonExportDocument {
        format_version: 1,
        metadata,
        extensions,
        entries,
    };

    serde_json::to_writer_pretty(&mut writer, &doc)
        .map_err(|e| DmapError::Export(e.to_string()))?;
    writer
        .write_all(b"\n")
        .map_err(|e| DmapError::Export(e.to_string()))?;
    writer.flush().map_err(|e| DmapError::Export(e.to_string()))?;
    Ok(count)
}

fn resolve_export_root(arena: &TreeArena, requested: NodeId) -> Result<NodeId> {
    if arena.is_empty() {
        return Ok(NodeId::NONE);
    }
    let root = if requested.is_some() {
        requested
    } else {
        arena.root()
    };
    if root.is_some() && root.index() >= arena.len() {
        return Err(DmapError::InvalidNodeId(root));
    }
    Ok(root)
}

fn compute_pct(node_bytes: u64, parent_bytes: u64, is_root: bool) -> f64 {
    if is_root {
        100.0
    } else if parent_bytes == 0 {
        0.0
    } else {
        (node_bytes as f64 / parent_bytes as f64) * 100.0
    }
}

pub(crate) fn write_csv_field<W: Write>(writer: &mut W, value: &str) -> Result<()> {
    if value.contains([',', '"', '\n', '\r']) {
        writer
            .write_all(b"\"")
            .map_err(|e| DmapError::Export(e.to_string()))?;
        for ch in value.chars() {
            if ch == '"' {
                writer
                    .write_all(b"\"\"")
                    .map_err(|e| DmapError::Export(e.to_string()))?;
            } else {
                let mut buf = [0u8; 4];
                writer
                    .write_all(ch.encode_utf8(&mut buf).as_bytes())
                    .map_err(|e| DmapError::Export(e.to_string()))?;
            }
        }
        writer
            .write_all(b"\"")
            .map_err(|e| DmapError::Export(e.to_string()))?;
    } else {
        writer
            .write_all(value.as_bytes())
            .map_err(|e| DmapError::Export(e.to_string()))?;
    }
    Ok(())
}

fn csv_escape_inline(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn format_flags_compact(flags: NodeFlags) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    if flags.contains(NodeFlags::HIDDEN) {
        parts.push("H");
    }
    if flags.contains(NodeFlags::SYSTEM) {
        parts.push("S");
    }
    if flags.contains(NodeFlags::COMPRESSED) {
        parts.push("C");
    }
    if flags.contains(NodeFlags::SPARSE) {
        parts.push("SP");
    }
    if flags.contains(NodeFlags::REPARSE_POINT) {
        parts.push("RP");
    }
    if flags.contains(NodeFlags::HARD_LINK_DUP) {
        parts.push("HL");
    }
    if flags.contains(NodeFlags::CLOUD_PLACEHOLDER) {
        parts.push("CL");
    }
    if flags.contains(NodeFlags::ACCESS_DENIED) {
        parts.push("AD");
    }
    parts.join("|")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeInput;

    fn sample_arena() -> (TreeArena, Vec<ExtStat>) {
        let mut arena = TreeArena::new();
        arena.set_path_separator('\\');
        let root = arena.add_root("C:\\", 0, NodeFlags::DIRECTORY).unwrap();
        let docs = arena
            .add_node(NodeInput::dir(root, "Docs, 2026", 1_700_000_000, NodeFlags::DIRECTORY))
            .unwrap();
        arena
            .add_node(NodeInput::file(
                docs,
                "report \"Q1\".pdf",
                10_000,
                12_288,
                1_709_210_040,
                NodeFlags::COMPRESSED,
            ))
            .unwrap();
        arena.rebuild_children_index();
        let agg = arena.aggregate(SizeMetric::Allocated);
        (arena, agg.ext_stats)
    }

    #[test]
    fn exports_valid_rfc4180_csv_and_json() {
        let (arena, exts) = sample_arena();

        let mut csv_buf = Vec::new();
        let rows = export_csv(
            &arena,
            &ExportOptions {
                csv_utf8_bom: false,
                ..ExportOptions::default()
            },
            &mut csv_buf,
        )
        .unwrap();
        assert_eq!(rows, 3);
        let csv_str = String::from_utf8(csv_buf).unwrap();
        assert!(csv_str.contains("\"C:\\Docs, 2026\\report \"\"Q1\"\".pdf\""));
        assert!(csv_str.contains(",pdf,2,12288,10000,100.00,0,0,2024-02-29T12:34:00Z,C"));

        let mut json_buf = Vec::new();
        let meta = ExportMetadata {
            target_path: "C:\\".into(),
            engine_used: "Parallel Fallback".into(),
            total_allocated_bytes: 12_288,
            total_logical_bytes: 10_000,
            total_files: 1,
            total_dirs: 1,
            ..ExportMetadata::default()
        };
        let jrows = export_json(&arena, &meta, &exts, &ExportOptions::default(), &mut json_buf)
            .unwrap();
        assert_eq!(jrows, 3);
        let parsed: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
        assert_eq!(parsed["format_version"], 1);
        assert_eq!(parsed["entries"].as_array().unwrap().len(), 3);
        assert_eq!(parsed["extensions"][0]["extension"], ".pdf");
    }
}
