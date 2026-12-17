//! Pure-Rust NTFS Master File Table (`$MFT`) binary record parser.
//!
//! Implements:
//! - `FILE` signature verification & Update Sequence Array (USA / Fixup) repair
//! - `$STANDARD_INFORMATION` (0x10)
//! - `$ATTRIBUTE_LIST` (0x20)
//! - `$FILE_NAME` (0x30) with Win32/DOS/POSIX namespace resolution & hard-link detection
//! - `$DATA` (0x80) resident & non-resident, compressed/sparse, WOF, and ADS support
//! - `$REPARSE_POINT` (0xC0) symlink, junction, WOF, and cloud placeholder detection
//! - NTFS variable-length Data Run list decoding (for fragmented `$MFT` and sparse runs)

use dmap_core::NodeFlags;

pub const FILE_RECORD_SIGNATURE: &[u8; 4] = b"FILE";

// MFT Record Header flags
pub const MFT_RECORD_IN_USE: u16 = 0x0001;
pub const MFT_RECORD_IS_DIRECTORY: u16 = 0x0002;

// NTFS Attribute Type codes
pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_REPARSE_POINT: u32 = 0xC0;
pub const ATTR_END: u32 = 0xFFFF_FFFF;

// Attribute header flags
pub const ATTR_FLAG_COMPRESSED: u16 = 0x0001;
pub const ATTR_FLAG_SPARSE: u16 = 0x8000;

// `$FILE_NAME` namespace identifiers
pub const NAMESPACE_POSIX: u8 = 0;
pub const NAMESPACE_WIN32: u8 = 1;
pub const NAMESPACE_DOS: u8 = 2;
pub const NAMESPACE_WIN32_AND_DOS: u8 = 3;

// Windows / NTFS File Attribute bitmask
pub const FILE_ATTR_HIDDEN: u32 = 0x0000_0002;
pub const FILE_ATTR_SYSTEM: u32 = 0x0000_0004;
pub const FILE_ATTR_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTR_SPARSE: u32 = 0x0000_0200;
pub const FILE_ATTR_REPARSE_POINT: u32 = 0x0000_0400;
pub const FILE_ATTR_COMPRESSED: u32 = 0x0000_0800;
pub const FILE_ATTR_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

// Reparse tags
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
pub const IO_REPARSE_TAG_WOF: u32 = 0x8000_0017;
pub const IO_REPARSE_TAG_ONEDRIVE: u32 = 0x8000_0021;

// Well-known NTFS File Reference Numbers (FRNs)
pub const MFT_RECORD_FRN: u64 = 0;
pub const ROOT_DIR_FRN: u64 = 5;
pub const BADCLUS_RECORD_FRN: u64 = 8;
pub const FIRST_USER_FRN: u64 = 16;

/// Lower 48-bit mask for extracting the File Reference Number (FRN) from a 64-bit NTFS reference.
pub const FRN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Seconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;
const FILETIME_TICKS_PER_SEC: i64 = 10_000_000;

/// Single decoded NTFS data run extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRun {
    /// Starting Virtual Cluster Number within the stream.
    pub vcn: u64,
    /// Starting Logical Cluster Number on disk (`None` for a sparse hole).
    pub lcn: Option<u64>,
    /// Length of this extent in clusters.
    pub cluster_count: u64,
}

/// One `$FILE_NAME` (0x30) link extracted from an MFT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFileName {
    pub parent_frn: u64,
    pub namespace: u8,
    pub name: String,
    pub mtime: i64,
}

/// One entry from a resident `$ATTRIBUTE_LIST` (0x20) attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrListEntry {
    pub attr_type: u32,
    pub starting_vcn: u64,
    pub target_frn: u64,
}

/// Parsed data extracted from a single in-use MFT record (either base or extension).
#[derive(Debug, Clone)]
pub struct ParsedMftRecord {
    /// Own File Reference Number (record index in `$MFT`).
    pub frn: u64,
    /// Base FRN if this is an extension record (`0` if this is a base record).
    pub base_frn: u64,
    /// True if `MFT_RECORD_IS_DIRECTORY` is set in the record header.
    pub is_directory: bool,
    /// Logical data size accumulated from `$DATA` attributes on this record.
    pub logical_size: u64,
    /// Allocated disk size accumulated from `$DATA` attributes on this record.
    pub allocated_size: u64,
    /// True if a `lowest_vcn == 0` sparse/compressed `$DATA` header supplied NTFS's total
    /// `compressed_size` (offset 64), which already covers all continuation VCN extents.
    pub has_total_compressed_size: bool,
    /// Non-sparse cluster bytes accumulated from `lowest_vcn > 0` continuation extents;
    /// merged into `allocated_size` only if the base stream did NOT supply `has_total_compressed_size`.
    pub continuation_sparse_allocated: u64,
    /// Best modification timestamp (Unix epoch seconds; `$STANDARD_INFORMATION` preferred).
    pub mtime: i64,
    /// Whether `mtime` came from `$STANDARD_INFORMATION`.
    pub has_std_info_mtime: bool,
    /// Node attribute flags derived from `$STANDARD_INFORMATION`, `$FILE_NAME`, `$DATA`, and `$REPARSE_POINT`.
    pub flags: NodeFlags,
    /// Reparse point tag if `$REPARSE_POINT` (0xC0) was present.
    pub reparse_tag: Option<u32>,
    /// All `$FILE_NAME` entries found in this record.
    pub names: Vec<ParsedFileName>,
    /// Extension FRNs referenced in `$ATTRIBUTE_LIST` (populated only when needed, e.g. Record 0).
    pub attr_list_entries: Vec<AttrListEntry>,
    /// True if `$ATTRIBUTE_LIST` was present on this record.
    pub has_attribute_list: bool,
}

/// Options controlling NTFS MFT record parsing.
#[derive(Debug, Clone, Copy)]
pub struct MftParseConfig {
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub include_ads: bool,
    pub collect_attr_list: bool,
}

/// Converts a Windows FILETIME (100-nanosecond ticks since 1601-01-01) to Unix epoch seconds.
#[inline]
pub fn filetime_to_unix_secs(filetime: u64) -> i64 {
    if filetime == 0 {
        return 0;
    }
    let secs = (filetime as i64) / FILETIME_TICKS_PER_SEC;
    secs.saturating_sub(WINDOWS_TO_UNIX_EPOCH_SECS)
}

/// Returns `true` if the NTFS reparse tag represents a Cloud Files / OneDrive placeholder.
#[inline]
pub const fn is_cloud_reparse_tag(tag: u32) -> bool {
    // Cloud Filter tags are 0x9000_001A .. 0x9000_F01A (masking nibble 12..15).
    (tag & 0xFFFF_0FFF) == 0x9000_001A || tag == IO_REPARSE_TAG_ONEDRIVE
}

/// Applies the NTFS Update Sequence Array (USA / Fixup) to a mutable MFT record buffer in-place.
///
/// Returns `true` if the `FILE` signature and all sector fixup markers are valid.
pub fn apply_fixup(record: &mut [u8], bytes_per_sector: u32) -> bool {
    if record.len() < 48 || &record[0..4] != FILE_RECORD_SIGNATURE {
        return false;
    }

    let usa_offset = read_u16_le(record, 4) as usize;
    let usa_count = read_u16_le(record, 6) as usize;
    if usa_count < 2 {
        return false;
    }

    let usa_bytes = usa_count.saturating_mul(2);
    if usa_offset < 42 || usa_offset.saturating_add(usa_bytes) > record.len() {
        return false;
    }

    let sector_count = usa_count - 1;
    // Standard NTFS USA stride is always 512 bytes; support native sector stride as fallback.
    let stride = if sector_count.saturating_mul(512) == record.len() {
        512usize
    } else if bytes_per_sector > 0
        && sector_count.saturating_mul(bytes_per_sector as usize) == record.len()
    {
        bytes_per_sector as usize
    } else if record.len().is_multiple_of(sector_count) && record.len() / sector_count >= 2 {
        record.len() / sector_count
    } else {
        return false;
    };

    let usn = read_u16_le(record, usa_offset);

    for s in 1..usa_count {
        let sector_tail = s * stride - 2;
        if sector_tail + 2 > record.len() {
            return false;
        }
        let observed = read_u16_le(record, sector_tail);
        if observed != usn {
            return false;
        }
        let saved_pos = usa_offset + s * 2;
        let b0 = record[saved_pos];
        let b1 = record[saved_pos + 1];
        record[sector_tail] = b0;
        record[sector_tail + 1] = b1;
    }

    true
}

/// Parses a single MFT record buffer (applying USA fixup in-place).
///
/// Returns `None` if the record is unused, deleted, corrupted, or fails signature/fixup validation.
pub fn parse_mft_record(
    record: &mut [u8],
    record_index: u64,
    config: MftParseConfig,
) -> Option<ParsedMftRecord> {
    if !apply_fixup(record, config.bytes_per_sector) {
        return None;
    }

    let record_flags = read_u16_le(record, 22);
    if (record_flags & MFT_RECORD_IN_USE) == 0 {
        return None;
    }

    let attrs_offset = read_u16_le(record, 20) as usize;
    let bytes_in_use = (read_u32_le(record, 24) as usize).min(record.len());
    if attrs_offset < 42 || attrs_offset >= bytes_in_use {
        return None;
    }

    let base_raw = read_u64_le(record, 32);
    let base_frn = base_raw & FRN_MASK;
    let is_directory = (record_flags & MFT_RECORD_IS_DIRECTORY) != 0;

    let mut flags = if is_directory {
        NodeFlags::DIRECTORY
    } else {
        NodeFlags::empty()
    };

    let mut parsed = ParsedMftRecord {
        frn: record_index,
        base_frn,
        is_directory,
        logical_size: 0,
        allocated_size: 0,
        has_total_compressed_size: false,
        continuation_sparse_allocated: 0,
        mtime: 0,
        has_std_info_mtime: false,
        flags,
        reparse_tag: None,
        names: Vec::new(),
        attr_list_entries: Vec::new(),
        has_attribute_list: false,
    };

    let effective_frn = if base_frn != 0 { base_frn } else { record_index };

    let mut pos = attrs_offset;
    while pos + 8 <= bytes_in_use {
        let attr_type = read_u32_le(record, pos);
        if attr_type == ATTR_END {
            break;
        }

        let attr_len = read_u32_le(record, pos + 4) as usize;
        if attr_len < 16 || pos.saturating_add(attr_len) > bytes_in_use {
            break;
        }

        let attr = &record[pos..pos + attr_len];
        let non_resident = attr[8] != 0;
        let name_len = attr[9] as usize;
        let name_offset = read_u16_le(attr, 10) as usize;
        let attr_flags = read_u16_le(attr, 12);

        match attr_type {
            ATTR_STANDARD_INFORMATION if !non_resident => {
                if let Some(val) = resident_value(attr)
                    && val.len() >= 36
                {
                    let mtime = filetime_to_unix_secs(read_u64_le(val, 8));
                    parsed.mtime = mtime;
                    parsed.has_std_info_mtime = true;
                    let dos_attrs = read_u32_le(val, 32);
                    flags |= ntfs_attrs_to_node_flags(dos_attrs);
                }
            }
            ATTR_FILE_NAME if !non_resident => {
                if let Some(val) = resident_value(attr)
                    && val.len() >= 66
                {
                    let parent_frn = read_u64_le(val, 0) & FRN_MASK;
                    let fn_mtime = filetime_to_unix_secs(read_u64_le(val, 16));
                    let fn_attrs = read_u32_le(val, 56);
                    let fn_name_len = val[64] as usize;
                    let namespace = val[65];
                    let name_bytes_end = 66usize.saturating_add(fn_name_len.saturating_mul(2));
                    if name_bytes_end <= val.len() {
                        let name = decode_utf16le(&val[66..name_bytes_end]);
                        flags |= ntfs_attrs_to_node_flags(fn_attrs);
                        if !parsed.has_std_info_mtime && fn_mtime != 0 {
                            parsed.mtime = fn_mtime;
                        }
                        parsed.names.push(ParsedFileName {
                            parent_frn,
                            namespace,
                            name,
                            mtime: fn_mtime,
                        });
                    }
                }
            }
            ATTR_DATA => {
                let is_named = name_len > 0;
                let is_wof_stream =
                    is_named && attr_name_equals(attr, name_offset, name_len, "WofCompressedData");
                let is_badclus_bad_stream = effective_frn == BADCLUS_RECORD_FRN
                    && is_named
                    && attr_name_equals(attr, name_offset, name_len, "$Bad");
                let should_count = !is_named || is_wof_stream || config.include_ads;

                if should_count {
                    if (attr_flags & ATTR_FLAG_COMPRESSED) != 0 {
                        flags |= NodeFlags::COMPRESSED;
                    }
                    if (attr_flags & ATTR_FLAG_SPARSE) != 0 {
                        flags |= NodeFlags::SPARSE;
                    }

                    if !non_resident {
                        if attr.len() >= 22 {
                            let val_len = read_u32_le(attr, 16) as u64;
                            // Only count logical size for unnamed stream or ADS (WofCompressedData is compressed storage only).
                            if !is_wof_stream {
                                parsed.logical_size = parsed.logical_size.saturating_add(val_len);
                            }
                            // Resident $DATA occupies 0 external clusters on disk.
                        }
                    } else if attr.len() >= 64 {
                        let lowest_vcn = read_u64_le(attr, 16);
                        let mapping_pairs_offset = read_u16_le(attr, 32) as usize;
                        let compression_unit = read_u16_le(attr, 34);
                        let is_sparse_or_compressed = compression_unit > 0
                            || (attr_flags & (ATTR_FLAG_COMPRESSED | ATTR_FLAG_SPARSE)) != 0;

                        if is_badclus_bad_stream {
                            // NTFS `$BadClus:$Bad` (FRN 8) virtually spans the entire volume as a
                            // sparse hole even when `ATTR_FLAG_SPARSE` is clear. Count only real
                            // physically mapped bad clusters (0 B on healthy disks).
                            if mapping_pairs_offset < attr.len() {
                                let runs = parse_data_runs(&attr[mapping_pairs_offset..]);
                                let bad_bytes = non_sparse_clusters(&runs)
                                    .saturating_mul(config.bytes_per_cluster as u64);
                                parsed.allocated_size =
                                    parsed.allocated_size.saturating_add(bad_bytes);
                                parsed.logical_size = parsed.logical_size.saturating_add(bad_bytes);
                            }
                        } else if lowest_vcn == 0 {
                            let raw_allocated = read_u64_le(attr, 40);
                            let data_size = read_u64_le(attr, 48);

                            if !is_wof_stream {
                                parsed.logical_size = parsed.logical_size.saturating_add(data_size);
                            }

                            let has_compressed_size_field = is_sparse_or_compressed
                                && mapping_pairs_offset >= 72
                                && attr.len() >= 72;

                            let alloc = if has_compressed_size_field {
                                // NTFS 3.1 sparse/compressed header carries total `compressed_size`
                                // at offset 64 covering ALL VCN extents of this stream.
                                parsed.has_total_compressed_size = true;
                                read_u64_le(attr, 64)
                            } else if is_sparse_or_compressed {
                                // Fallback: sum actual non-sparse clusters from data runs.
                                if mapping_pairs_offset < attr.len() {
                                    let runs = parse_data_runs(&attr[mapping_pairs_offset..]);
                                    non_sparse_clusters(&runs)
                                        .saturating_mul(config.bytes_per_cluster as u64)
                                } else {
                                    raw_allocated
                                }
                            } else {
                                raw_allocated
                            };

                            parsed.allocated_size = parsed.allocated_size.saturating_add(alloc);
                        } else if is_sparse_or_compressed && mapping_pairs_offset < attr.len() {
                            // Continuation extent (`lowest_vcn > 0`): record non-sparse cluster
                            // bytes separately so we NEVER double-count streams whose `lowest_vcn == 0`
                            // extent already reported total `compressed_size`.
                            let runs = parse_data_runs(&attr[mapping_pairs_offset..]);
                            let alloc = non_sparse_clusters(&runs)
                                .saturating_mul(config.bytes_per_cluster as u64);
                            parsed.continuation_sparse_allocated =
                                parsed.continuation_sparse_allocated.saturating_add(alloc);
                        }
                    }
                }
            }
            ATTR_REPARSE_POINT => {
                flags |= NodeFlags::REPARSE_POINT;
                if !non_resident
                    && let Some(val) = resident_value(attr)
                    && val.len() >= 4
                {
                    let tag = read_u32_le(val, 0);
                    parsed.reparse_tag = Some(tag);
                    if is_cloud_reparse_tag(tag) {
                        flags |= NodeFlags::CLOUD_PLACEHOLDER;
                    }
                    if tag == IO_REPARSE_TAG_WOF {
                        flags |= NodeFlags::COMPRESSED;
                    }
                }
            }
            ATTR_ATTRIBUTE_LIST => {
                parsed.has_attribute_list = true;
                if config.collect_attr_list && !non_resident
                    && let Some(val) = resident_value(attr)
                {
                    parse_attribute_list_entries(val, &mut parsed.attr_list_entries);
                }
            }
            _ => {}
        }

        pos = pos.saturating_add(attr_len);
    }

    parsed.flags = flags;
    Some(parsed)
}

/// Extracts all non-resident unnamed `$DATA` (0x80) data runs from an already-fixed-up MFT record.
/// Used to locate fragmented `$MFT` extents from Record 0 (and any extension records of Record 0).
pub fn extract_unnamed_data_runs(fixed_record: &[u8]) -> Vec<DataRun> {
    if fixed_record.len() < 48 || &fixed_record[0..4] != FILE_RECORD_SIGNATURE {
        return Vec::new();
    }
    let attrs_offset = read_u16_le(fixed_record, 20) as usize;
    let bytes_in_use = (read_u32_le(fixed_record, 24) as usize).min(fixed_record.len());
    if attrs_offset < 42 || attrs_offset >= bytes_in_use {
        return Vec::new();
    }

    let mut runs = Vec::new();
    let mut pos = attrs_offset;
    while pos + 8 <= bytes_in_use {
        let attr_type = read_u32_le(fixed_record, pos);
        if attr_type == ATTR_END {
            break;
        }
        let attr_len = read_u32_le(fixed_record, pos + 4) as usize;
        if attr_len < 16 || pos.saturating_add(attr_len) > bytes_in_use {
            break;
        }
        let attr = &fixed_record[pos..pos + attr_len];
        let non_resident = attr[8] != 0;
        let name_len = attr[9];

        if attr_type == ATTR_DATA && non_resident && name_len == 0 && attr.len() >= 64 {
            let lowest_vcn = read_u64_le(attr, 16);
            let mp_offset = read_u16_le(attr, 32) as usize;
            if mp_offset < attr.len() {
                let mut part = parse_data_runs_from_vcn(&attr[mp_offset..], lowest_vcn);
                runs.append(&mut part);
            }
        }

        pos = pos.saturating_add(attr_len);
    }

    runs
}

/// Decodes an NTFS non-resident data runlist starting at VCN 0.
pub fn parse_data_runs(bytes: &[u8]) -> Vec<DataRun> {
    parse_data_runs_from_vcn(bytes, 0)
}

/// Decodes an NTFS non-resident data runlist starting at `start_vcn`.
pub fn parse_data_runs_from_vcn(bytes: &[u8], start_vcn: u64) -> Vec<DataRun> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut current_vcn = start_vcn;
    let mut current_lcn: i64 = 0;

    while pos < bytes.len() {
        let header = bytes[pos];
        if header == 0 {
            break;
        }
        pos += 1;

        let len_size = (header & 0x0F) as usize;
        let offset_size = ((header >> 4) & 0x0F) as usize;
        if len_size == 0 || len_size > 8 || offset_size > 8 {
            break;
        }
        if pos + len_size + offset_size > bytes.len() {
            break;
        }

        let cluster_count = read_unsigned_varint(&bytes[pos..pos + len_size]);
        pos += len_size;

        let lcn = if offset_size == 0 {
            // Sparse run (no physical clusters allocated).
            None
        } else {
            let delta = read_signed_varint(&bytes[pos..pos + offset_size]);
            pos += offset_size;
            current_lcn = current_lcn.saturating_add(delta);
            if current_lcn < 0 {
                break;
            }
            Some(current_lcn as u64)
        };

        if cluster_count > 0 {
            runs.push(DataRun {
                vcn: current_vcn,
                lcn,
                cluster_count,
            });
            current_vcn = current_vcn.saturating_add(cluster_count);
        }
    }

    runs
}

/// Resolves a record's raw `$FILE_NAME` list by dropping redundant DOS 8.3 aliases when a Win32/POSIX
/// name exists for the same parent directory, preserving genuine hard links.
///
/// Returns deduplicated links where index `0` is the primary link and indices `1..` are secondary hard links.
pub fn resolve_file_names(names: &[ParsedFileName]) -> Vec<&ParsedFileName> {
    if names.is_empty() {
        return Vec::new();
    }
    if names.len() == 1 {
        return vec![&names[0]];
    }

    // Separate non-DOS (Win32 / Win32+DOS / POSIX) from pure DOS 8.3 names.
    let mut primary: Vec<&ParsedFileName> = names
        .iter()
        .filter(|n| n.namespace != NAMESPACE_DOS)
        .collect();

    if primary.is_empty() {
        // Record only has DOS names; keep them as fallback.
        return names.iter().collect();
    }

    // Keep any DOS-only name whose parent_frn has no non-DOS counterpart.
    for dos_name in names.iter().filter(|n| n.namespace == NAMESPACE_DOS) {
        if !primary.iter().any(|p| p.parent_frn == dos_name.parent_frn) {
            primary.push(dos_name);
        }
    }

    // Deduplicate identical (parent_frn, name) pairs that can occasionally appear across extension records.
    let mut deduped: Vec<&ParsedFileName> = Vec::with_capacity(primary.len());
    for candidate in primary {
        if !deduped
            .iter()
            .any(|existing| existing.parent_frn == candidate.parent_frn && existing.name == candidate.name)
        {
            deduped.push(candidate);
        }
    }

    deduped
}

fn parse_attribute_list_entries(bytes: &[u8], out: &mut Vec<AttrListEntry>) {
    let mut pos = 0usize;
    while pos + 26 <= bytes.len() {
        let attr_type = read_u32_le(bytes, pos);
        let record_len = read_u16_le(bytes, pos + 4) as usize;
        if record_len < 26 || pos.saturating_add(record_len) > bytes.len() {
            break;
        }
        let starting_vcn = read_u64_le(bytes, pos + 8);
        let target_frn = read_u64_le(bytes, pos + 16) & FRN_MASK;
        out.push(AttrListEntry {
            attr_type,
            starting_vcn,
            target_frn,
        });
        pos = pos.saturating_add(record_len);
    }
}

#[inline]
fn resident_value(attr: &[u8]) -> Option<&[u8]> {
    if attr.len() < 22 {
        return None;
    }
    let val_len = read_u32_le(attr, 16) as usize;
    let val_offset = read_u16_le(attr, 20) as usize;
    let end = val_offset.saturating_add(val_len);
    if end <= attr.len() {
        Some(&attr[val_offset..end])
    } else {
        None
    }
}

#[inline]
fn ntfs_attrs_to_node_flags(attrs: u32) -> NodeFlags {
    let mut flags = NodeFlags::empty();
    if (attrs & FILE_ATTR_HIDDEN) != 0 {
        flags |= NodeFlags::HIDDEN;
    }
    if (attrs & FILE_ATTR_SYSTEM) != 0 {
        flags |= NodeFlags::SYSTEM;
    }
    if (attrs & FILE_ATTR_COMPRESSED) != 0 {
        flags |= NodeFlags::COMPRESSED;
    }
    if (attrs & FILE_ATTR_SPARSE) != 0 {
        flags |= NodeFlags::SPARSE;
    }
    if (attrs & FILE_ATTR_REPARSE_POINT) != 0 {
        flags |= NodeFlags::REPARSE_POINT;
    }
    if (attrs & (FILE_ATTR_OFFLINE | FILE_ATTR_RECALL_ON_DATA_ACCESS | FILE_ATTR_RECALL_ON_OPEN))
        != 0
    {
        flags |= NodeFlags::CLOUD_PLACEHOLDER;
    }
    flags
}

#[inline]
fn non_sparse_clusters(runs: &[DataRun]) -> u64 {
    runs.iter()
        .filter(|r| r.lcn.is_some())
        .map(|r| r.cluster_count)
        .fold(0u64, u64::saturating_add)
}

fn attr_name_equals(attr: &[u8], name_offset: usize, name_len: usize, expected_ascii: &str) -> bool {
    if name_len != expected_ascii.len() {
        return false;
    }
    let end = name_offset.saturating_add(name_len.saturating_mul(2));
    if end > attr.len() {
        return false;
    }
    for (i, expected_byte) in expected_ascii.bytes().enumerate() {
        let cu = read_u16_le(attr, name_offset + i * 2);
        if cu != expected_byte as u16 {
            return false;
        }
    }
    true
}

/// Decodes little-endian UTF-16 bytes into a UTF-8 `String` with an ASCII fast path.
pub fn decode_utf16le(bytes: &[u8]) -> String {
    let unit_count = bytes.len() / 2;
    let mut out = String::with_capacity(unit_count);

    let pairs = bytes.as_chunks::<2>().0;
    // Fast path: check if all code units are pure ASCII (covers >95% of filenames).
    let mut all_ascii = true;
    for chunk in pairs {
        if chunk[1] != 0 || chunk[0] >= 0x80 {
            all_ascii = false;
            break;
        }
    }
    if all_ascii {
        for chunk in pairs {
            out.push(chunk[0] as char);
        }
        return out;
    }

    let iter = pairs.iter().map(|&c| u16::from_le_bytes(c));
    for ch in char::decode_utf16(iter) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    out
}

#[inline]
fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

#[inline]
fn read_u64_le(buf: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ])
}

#[inline]
fn read_unsigned_varint(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for (i, &b) in bytes.iter().enumerate() {
        val |= (b as u64) << (i * 8);
    }
    val
}

#[inline]
fn read_signed_varint(bytes: &[u8]) -> i64 {
    let mut val = 0u64;
    for (i, &b) in bytes.iter().enumerate() {
        val |= (b as u64) << (i * 8);
    }
    let sign_bit = 1u64 << (bytes.len() * 8 - 1);
    if (val & sign_bit) != 0 && bytes.len() < 8 {
        val |= !((1u64 << (bytes.len() * 8)) - 1);
    }
    val as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to build a valid 1024-byte synthetic MFT record with USA fixup applied.
    pub(crate) fn build_synthetic_record(
        flags: u16,
        base_frn: u64,
        attrs_payload: &[u8],
        usn: u16,
    ) -> Vec<u8> {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(FILE_RECORD_SIGNATURE);
        let usa_offset: u16 = 48;
        let usa_count: u16 = 3; // 1 USN + 2 sectors (512 * 2 = 1024)
        let attrs_offset: u16 = 56;

        rec[4..6].copy_from_slice(&usa_offset.to_le_bytes());
        rec[6..8].copy_from_slice(&usa_count.to_le_bytes());
        rec[20..22].copy_from_slice(&attrs_offset.to_le_bytes());
        rec[22..24].copy_from_slice(&flags.to_le_bytes());

        let end = attrs_offset as usize + attrs_payload.len() + 4;
        assert!(end <= 1024);
        rec[24..28].copy_from_slice(&(end as u32).to_le_bytes());
        rec[28..32].copy_from_slice(&1024u32.to_le_bytes());
        rec[32..40].copy_from_slice(&base_frn.to_le_bytes());

        let start = attrs_offset as usize;
        rec[start..start + attrs_payload.len()].copy_from_slice(attrs_payload);
        rec[start + attrs_payload.len()..start + attrs_payload.len() + 4]
            .copy_from_slice(&ATTR_END.to_le_bytes());

        // Write USA array and stamp USN onto the end of each 512-byte sector.
        rec[usa_offset as usize..usa_offset as usize + 2].copy_from_slice(&usn.to_le_bytes());
        for s in 1..=2usize {
            let tail = s * 512 - 2;
            let saved_pos = usa_offset as usize + s * 2;
            rec[saved_pos] = rec[tail];
            rec[saved_pos + 1] = rec[tail + 1];
            rec[tail..tail + 2].copy_from_slice(&usn.to_le_bytes());
        }

        rec
    }

    pub(crate) fn encode_resident_attr(attr_type: u32, name_utf16: &[u16], value: &[u8]) -> Vec<u8> {
        let name_offset: u16 = 24;
        let name_bytes = name_utf16.len() * 2;
        let value_offset = ((name_offset as usize + name_bytes + 7) & !7) as u16;
        let total_len = ((value_offset as usize + value.len() + 7) & !7) as u32;

        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&attr_type.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 0; // resident
        buf[9] = name_utf16.len() as u8;
        buf[10..12].copy_from_slice(&name_offset.to_le_bytes());
        buf[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        buf[20..22].copy_from_slice(&value_offset.to_le_bytes());

        for (i, &cu) in name_utf16.iter().enumerate() {
            let p = name_offset as usize + i * 2;
            buf[p..p + 2].copy_from_slice(&cu.to_le_bytes());
        }
        buf[value_offset as usize..value_offset as usize + value.len()].copy_from_slice(value);
        buf
    }

    pub(crate) fn encode_file_name_value(parent_frn: u64, namespace: u8, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let mut val = vec![0u8; 66 + utf16.len() * 2];
        val[0..8].copy_from_slice(&parent_frn.to_le_bytes());
        val[64] = utf16.len() as u8;
        val[65] = namespace;
        for (i, cu) in utf16.into_iter().enumerate() {
            val[66 + i * 2..68 + i * 2].copy_from_slice(&cu.to_le_bytes());
        }
        val
    }

    pub(crate) fn encode_non_resident_data(
        lowest_vcn: u64,
        allocated_size: u64,
        data_size: u64,
        attr_flags: u16,
        compression_unit: u16,
        compressed_size: Option<u64>,
        data_runs: &[u8],
    ) -> Vec<u8> {
        let mp_offset: u16 = if compressed_size.is_some() { 72 } else { 64 };
        let total_len = ((mp_offset as usize + data_runs.len() + 7) & !7) as u32;
        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 1; // non-resident
        buf[12..14].copy_from_slice(&attr_flags.to_le_bytes());
        buf[16..24].copy_from_slice(&lowest_vcn.to_le_bytes());
        buf[32..34].copy_from_slice(&mp_offset.to_le_bytes());
        buf[34..36].copy_from_slice(&compression_unit.to_le_bytes());
        buf[40..48].copy_from_slice(&allocated_size.to_le_bytes());
        buf[48..56].copy_from_slice(&data_size.to_le_bytes());
        buf[56..64].copy_from_slice(&data_size.to_le_bytes());
        if let Some(cs) = compressed_size {
            buf[64..72].copy_from_slice(&cs.to_le_bytes());
        }
        buf[mp_offset as usize..mp_offset as usize + data_runs.len()].copy_from_slice(data_runs);
        buf
    }

    #[test]
    fn parses_data_runs_with_positive_negative_and_sparse_extents() {
        // Run 1: len=16 (1 byte), lcn_delta=+100 (1 byte) -> header 0x11, 0x10, 0x64
        // Run 2: len=8 (1 byte), sparse (offset_size=0) -> header 0x01, 0x08
        // Run 3: len=4 (1 byte), lcn_delta=-20 (0xEC signed) -> header 0x11, 0x04, 0xEC
        // End: 0x00
        let raw = [0x11u8, 0x10, 0x64, 0x01, 0x08, 0x11, 0x04, 0xEC, 0x00];
        let runs = parse_data_runs(&raw);
        assert_eq!(
            runs,
            vec![
                DataRun { vcn: 0, lcn: Some(100), cluster_count: 16 },
                DataRun { vcn: 16, lcn: None, cluster_count: 8 },
                DataRun { vcn: 24, lcn: Some(80), cluster_count: 4 },
            ]
        );
    }

    #[test]
    fn fixup_detects_corrupted_sector_and_repairs_valid_record() {
        let fn_attr = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(ROOT_DIR_FRN, NAMESPACE_WIN32, "hello.txt"),
        );
        let data_attr = encode_resident_attr(ATTR_DATA, &[], b"1234567890");
        let mut payload = Vec::new();
        payload.extend_from_slice(&fn_attr);
        payload.extend_from_slice(&data_attr);

        let mut rec = build_synthetic_record(MFT_RECORD_IN_USE, 0, &payload, 0x4242);
        let cfg = MftParseConfig {
            bytes_per_sector: 512,
            bytes_per_cluster: 4096,
            include_ads: true,
            collect_attr_list: false,
        };

        let parsed = parse_mft_record(&mut rec, 100, cfg).expect("valid record should parse");
        assert_eq!(parsed.logical_size, 10);
        assert_eq!(parsed.allocated_size, 0); // resident data = 0 external clusters
        assert_eq!(parsed.names.len(), 1);
        assert_eq!(parsed.names[0].name, "hello.txt");

        // Corrupt sector 1 tail USN -> must be rejected safely.
        let mut broken = build_synthetic_record(MFT_RECORD_IN_USE, 0, &payload, 0x4242);
        broken[510] ^= 0xFF;
        assert!(parse_mft_record(&mut broken, 100, cfg).is_none());
    }

    #[test]
    fn prefers_win32_over_dos_and_detects_compressed_and_cloud_placeholder() {
        let dos = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(ROOT_DIR_FRN, NAMESPACE_DOS, "LONGFI~1.BIN"),
        );
        let win32 = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(ROOT_DIR_FRN, NAMESPACE_WIN32, "LongFileName.bin"),
        );
        let hardlink = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(42, NAMESPACE_WIN32, "HardLinkCopy.bin"),
        );
        let compressed_data = encode_non_resident_data(
            0,
            65_536,
            60_000,
            ATTR_FLAG_COMPRESSED,
            4,
            Some(16_384),
            &[0x00],
        );
        let reparse = encode_resident_attr(
            ATTR_REPARSE_POINT,
            &[],
            &0x9000_101Au32.to_le_bytes(),
        );

        let mut payload = Vec::new();
        payload.extend_from_slice(&dos);
        payload.extend_from_slice(&win32);
        payload.extend_from_slice(&hardlink);
        payload.extend_from_slice(&compressed_data);
        payload.extend_from_slice(&reparse);

        let mut rec = build_synthetic_record(MFT_RECORD_IN_USE, 0, &payload, 0x1111);
        let cfg = MftParseConfig {
            bytes_per_sector: 512,
            bytes_per_cluster: 4096,
            include_ads: true,
            collect_attr_list: false,
        };

        let parsed = parse_mft_record(&mut rec, 200, cfg).unwrap();
        assert_eq!(parsed.logical_size, 60_000);
        assert_eq!(parsed.allocated_size, 16_384);
        assert!(parsed.flags.contains(NodeFlags::COMPRESSED));
        assert!(parsed.flags.contains(NodeFlags::REPARSE_POINT));
        assert!(parsed.flags.contains(NodeFlags::CLOUD_PLACEHOLDER));

        let resolved = resolve_file_names(&parsed.names);
        assert_eq!(resolved.len(), 2); // DOS alias dropped; both Win32 hard links kept.
        assert_eq!(resolved[0].name, "LongFileName.bin");
        assert_eq!(resolved[1].name, "HardLinkCopy.bin");
        assert_eq!(resolved[1].parent_frn, 42);
    }

    fn encode_named_non_resident_data(
        stream_name: &str,
        allocated_size: u64,
        data_size: u64,
        attr_flags: u16,
        data_runs: &[u8],
    ) -> Vec<u8> {
        let name_utf16: Vec<u16> = stream_name.encode_utf16().collect();
        let name_offset: u16 = 64;
        let mp_offset: u16 = name_offset + (name_utf16.len() * 2) as u16;
        let total_len = ((mp_offset as usize + data_runs.len() + 7) & !7) as u32;
        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 1; // non-resident
        buf[9] = name_utf16.len() as u8;
        buf[10..12].copy_from_slice(&name_offset.to_le_bytes());
        buf[12..14].copy_from_slice(&attr_flags.to_le_bytes());
        buf[32..34].copy_from_slice(&mp_offset.to_le_bytes());
        buf[40..48].copy_from_slice(&allocated_size.to_le_bytes());
        buf[48..56].copy_from_slice(&data_size.to_le_bytes());
        buf[56..64].copy_from_slice(&data_size.to_le_bytes());
        for (i, cu) in name_utf16.into_iter().enumerate() {
            let pos = name_offset as usize + i * 2;
            buf[pos..pos + 2].copy_from_slice(&cu.to_le_bytes());
        }
        buf[mp_offset as usize..mp_offset as usize + data_runs.len()].copy_from_slice(data_runs);
        buf
    }

    #[test]
    fn badclus_sparse_stream_does_not_inflate_volume_totals() {
        let cfg = MftParseConfig {
            bytes_per_sector: 512,
            bytes_per_cluster: 4096,
            include_ads: true,
            collect_attr_list: false,
        };
        let fn_attr = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(ROOT_DIR_FRN, NAMESPACE_WIN32_AND_DOS, "$BadClus"),
        );

        // Healthy volume: `$Bad` stream has raw_allocated = data_size = 500 GiB, attr_flags = 0,
        // and a single sparse run (offset_size = 0) covering all clusters.
        let vol_size = 500u64 * 1024 * 1024 * 1024;
        let sparse_only_run = [0x04u8, 0x00, 0x00, 0x00, 0x08, 0x00]; // sparse run, 0 real clusters
        let bad_attr =
            encode_named_non_resident_data("$Bad", vol_size, vol_size, 0, &sparse_only_run);
        let mut payload = Vec::new();
        payload.extend_from_slice(&fn_attr);
        payload.extend_from_slice(&bad_attr);

        let mut rec = build_synthetic_record(MFT_RECORD_IN_USE, 0, &payload, 0x3333);
        let parsed = parse_mft_record(&mut rec, BADCLUS_RECORD_FRN, cfg).unwrap();
        assert_eq!(parsed.allocated_size, 0);
        assert_eq!(parsed.logical_size, 0);

        // Disk with 3 actual bad clusters (12 KiB) mapped at LCN 50.
        let bad_runs = [0x01u8, 0x10, 0x11, 0x03, 0x32, 0x00];
        let bad_attr_real =
            encode_named_non_resident_data("$Bad", vol_size, vol_size, 0, &bad_runs);
        let mut payload2 = Vec::new();
        payload2.extend_from_slice(&fn_attr);
        payload2.extend_from_slice(&bad_attr_real);

        let mut rec2 = build_synthetic_record(MFT_RECORD_IN_USE, 0, &payload2, 0x3334);
        let parsed2 = parse_mft_record(&mut rec2, BADCLUS_RECORD_FRN, cfg).unwrap();
        assert_eq!(parsed2.allocated_size, 3 * 4096);
        assert_eq!(parsed2.logical_size, 3 * 4096);
    }

    #[test]
    fn sparse_multi_extent_uses_total_compressed_size_without_double_counting() {
        let cfg = MftParseConfig {
            bytes_per_sector: 512,
            bytes_per_cluster: 4096,
            include_ads: true,
            collect_attr_list: false,
        };

        // Base record (lowest_vcn = 0): SPARSE with compression_unit = 0 and 72-byte header
        // carrying total compressed_size = 32 KiB across all extents.
        let fn_attr = encode_resident_attr(
            ATTR_FILE_NAME,
            &[],
            &encode_file_name_value(ROOT_DIR_FRN, NAMESPACE_WIN32, "disk.qcow2"),
        );
        let base_data = encode_non_resident_data(
            0,
            65_536,
            65_536,
            ATTR_FLAG_SPARSE,
            0,
            Some(32_768),
            &[0x11, 0x04, 0x10, 0x00], // 4 clusters = 16 KiB in base extent
        );
        let mut base_payload = Vec::new();
        base_payload.extend_from_slice(&fn_attr);
        base_payload.extend_from_slice(&base_data);
        let mut base_raw = build_synthetic_record(MFT_RECORD_IN_USE, 0, &base_payload, 0x5101);
        let base_rec = parse_mft_record(&mut base_raw, 500, cfg).unwrap();

        assert!(base_rec.has_total_compressed_size);
        assert_eq!(base_rec.logical_size, 65_536);
        assert_eq!(base_rec.allocated_size, 32_768);
        assert_eq!(base_rec.continuation_sparse_allocated, 0);

        // Extension record (lowest_vcn = 8): 64-byte header (no compressed_size), 4 clusters = 16 KiB.
        let ext_data = encode_non_resident_data(
            8,
            0,
            0,
            ATTR_FLAG_SPARSE,
            0,
            None,
            &[0x11, 0x04, 0x20, 0x00],
        );
        let mut ext_raw = build_synthetic_record(MFT_RECORD_IN_USE, 500, &ext_data, 0x5102);
        let ext_rec = parse_mft_record(&mut ext_raw, 501, cfg).unwrap();

        assert!(!ext_rec.has_total_compressed_size);
        assert_eq!(ext_rec.allocated_size, 0);
        assert_eq!(ext_rec.continuation_sparse_allocated, 16_384);
    }
}
