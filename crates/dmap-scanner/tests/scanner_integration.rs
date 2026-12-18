//! Integration tests for Stage 2 scanning engines (Fallback + NTFS $MFT parser/builder).
//!
//! Verifies all Stage 2 acceptance criteria:
//! 1. Hard links are deduplicated (not double-counted) while preserving leaf logical size.
//! 2. Directory junctions / symlinks pointing back to ancestors do NOT cause infinite loops or double counting.
//! 3. Mid-scan and pre-scan cancellation cleanly release threads and OS handles.
//! 4. Live progress events flow across scan lifecycle phases.
//! 5. Synthetic NTFS `$MFT` binary records (`FILE` + USA Fixup, `$FILE_NAME` Win32/DOS/hard links,
//!    `$DATA` resident/non-resident/compressed/sparse/ADS, `$ATTRIBUTE_LIST` extension merging,
//!    `$REPARSE_POINT` cloud placeholders, system metadata, orphans, and subtree extraction)
//!    parse and aggregate accurately.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dmap_core::{DmapError, NodeFlags, SizeMetric};
use dmap_scanner::mft::parser::{
    ATTR_DATA, ATTR_END, ATTR_FILE_NAME, ATTR_FLAG_COMPRESSED, ATTR_REPARSE_POINT,
    FILE_RECORD_SIGNATURE, MFT_RECORD_IN_USE, MFT_RECORD_IS_DIRECTORY, MftParseConfig,
    NAMESPACE_DOS, NAMESPACE_WIN32, ROOT_DIR_FRN, parse_mft_record,
};
use dmap_scanner::mft::tree_builder::{
    MftTreeBuildConfig, NTFS_METADATA_DIR_NAME, build_tree_from_mft_records, extract_subtree,
};
use dmap_scanner::{ScanEngineKind, ScanOptions, ScanPhase, is_elevated, scan_path};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dmap_test_{prefix}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&path).expect("failed to create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        // Remove junctions first so remove_dir_all never stumbles on old Windows versions.
        let junction = self.path.join("sub").join("loop_junction");
        if junction.exists() {
            let _ = fs::remove_dir(&junction);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn fallback_deduplicates_hard_links_and_prevents_junction_loops() {
    let tmp = TempTestDir::new("hl_junc");
    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub).unwrap();

    // Create a 32 KiB payload file + a second hard link in `sub/`.
    let payload = vec![0xABu8; 32 * 1024];
    let file_a = tmp.path().join("original.bin");
    let file_b = sub.join("hardlink_copy.bin");
    fs::write(&file_a, &payload).unwrap();
    fs::hard_link(&file_a, &file_b).expect("hard_link creation should succeed on local FS");

    // Also add an independent 4 KiB text file.
    let small = sub.join("notes.txt");
    fs::write(&small, vec![b'X'; 4096]).unwrap();

    // Create a directory junction (Windows) or symlink (Unix) pointing back to `tmp` (infinite loop trap!).
    let loop_link = sub.join("loop_junction");
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                loop_link.to_str().unwrap(),
                tmp.path().to_str().unwrap(),
            ])
            .status()
            .expect("failed to execute mklink /J");
        assert!(status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tmp.path(), &loop_link).unwrap();
    }

    let opts = ScanOptions {
        engine: ScanEngineKind::ParallelFallback,
        deduplicate_hard_links: true,
        ..ScanOptions::default()
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<dmap_scanner::ScanProgress>();
    let result = scan_path(tmp.path(), &opts, cancel, Some(tx)).expect("scan should succeed");

    // Verify hard link was counted ONCE (32 KiB + 4 KiB = 36 KiB), not doubled (68 KiB).
    assert_eq!(result.summary.total_logical_bytes, 36 * 1024);
    assert_eq!(result.summary.hard_link_duplicates, 1);
    assert!(
        result.summary.total_allocated_bytes >= 36 * 1024
            && result.summary.total_allocated_bytes < 64 * 1024,
        "allocated size {} should reflect deduplicated single copy, not double count",
        result.summary.total_allocated_bytes
    );

    // Verify there is exactly 1 HARD_LINK_DUP leaf node whose own logical_size is still 32 KiB and allocated_size is 0.
    let dup_nodes: Vec<_> = result
        .arena
        .nodes()
        .iter()
        .filter(|n| n.is_hard_link_dup())
        .collect();
    assert_eq!(dup_nodes.len(), 1);
    assert_eq!(dup_nodes[0].logical_size, 32 * 1024);
    assert_eq!(dup_nodes[0].allocated_size, 0);

    // Verify junction / symlink was recorded with REPARSE_POINT flag and NOT traversed (0 children).
    let reparse_id = result
        .arena
        .nodes()
        .iter()
        .enumerate()
        .find(|(_, n)| n.flags.contains(NodeFlags::REPARSE_POINT))
        .map(|(i, _)| dmap_core::NodeId(i as u32))
        .expect("junction/symlink node should be present with REPARSE_POINT flag");
    assert_eq!(result.arena.name(reparse_id), "loop_junction");
    assert!(
        result.arena.children(reparse_id).is_empty(),
        "junction/symlink must never be traversed"
    );

    // Verify progress channel observed start and completion phases.
    let phases: Vec<ScanPhase> = rx.try_iter().map(|p| p.phase).collect();
    assert!(phases.contains(&ScanPhase::Initializing));
    assert!(phases.contains(&ScanPhase::Completed));
}

#[test]
fn cancellation_aborts_cleanly_and_releases_handles() {
    let tmp = TempTestDir::new("cancel");
    for d in 0..16 {
        let dir = tmp.path().join(format!("dir_{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..20 {
            fs::write(dir.join(format!("file_{f:02}.dat")), b"payload").unwrap();
        }
    }

    // 1. Pre-cancelled scan must return ScanCancelled immediately.
    let cancel_pre = Arc::new(AtomicBool::new(true));
    let res_pre = scan_path(
        tmp.path(),
        &ScanOptions {
            engine: ScanEngineKind::ParallelFallback,
            ..ScanOptions::default()
        },
        cancel_pre,
        None,
    );
    assert!(matches!(res_pre, Err(DmapError::ScanCancelled)));

    // 2. Mid-scan cancellation triggered from progress receiver thread.
    let cancel_mid = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_mid);
    let (tx, rx) = mpsc::channel::<dmap_scanner::ScanProgress>();

    let watcher = std::thread::spawn(move || {
        while let Ok(progress) = rx.recv() {
            if progress.phase == ScanPhase::WalkingFilesystem {
                cancel_trigger.store(true, Ordering::Relaxed);
                break;
            }
        }
    });

    let opts = ScanOptions {
        engine: ScanEngineKind::ParallelFallback,
        progress_interval: Duration::from_millis(0),
        max_threads: Some(2),
        ..ScanOptions::default()
    };
    let res_mid = scan_path(tmp.path(), &opts, cancel_mid, Some(tx));
    let _ = watcher.join();
    // Depending on OS cache speed, either it cancelled cleanly or finished right before the flag landed.
    assert!(
        res_mid.is_ok() || matches!(res_mid, Err(DmapError::ScanCancelled)),
        "unexpected error on mid-scan cancel: {res_mid:?}"
    );

    // 3. Verify no OS directory handles were leaked by deleting & recreating a subdirectory inside tmp.
    let victim = tmp.path().join("dir_00");
    fs::remove_dir_all(&victim).expect("all directory handles must be released after cancel");
}

#[test]
#[allow(clippy::needless_return)] // the trailing block is Windows-only
fn forced_mft_without_elevation_reports_elevation_required() {
    if is_elevated() {
        // When running as Administrator, forcing MFT on the current volume root should succeed!
        let cwd = std::env::current_dir().unwrap();
        let vol = dmap_scanner::volume_for_path(&cwd).unwrap().unwrap();
        if vol.fs_type.is_ntfs() {
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = ScanOptions {
                engine: ScanEngineKind::NtfsMft,
                ..ScanOptions::default()
            };
            let res = scan_path(&vol.mount_point, &opts, cancel, None);
            assert!(res.is_ok(), "elevated MFT scan should succeed: {res:?}");
        }
        return;
    }

    #[cfg(windows)]
    {
        let cwd = std::env::current_dir().unwrap();
        let vol = dmap_scanner::volume_for_path(&cwd).unwrap().unwrap();
        if vol.fs_type.is_ntfs() {
            let cancel = Arc::new(AtomicBool::new(false));
            let opts = ScanOptions {
                engine: ScanEngineKind::NtfsMft,
                ..ScanOptions::default()
            };
            let err = scan_path(&vol.mount_point, &opts, cancel, None)
                .expect_err("unprivileged forced MFT scan must return ElevationRequired");
            assert!(
                matches!(err, DmapError::ElevationRequired { .. }),
                "expected ElevationRequired, got {err:?}"
            );
        }
    }
}

#[test]
fn synthetic_binary_mft_end_to_end_pipeline() {
    // Helper functions to synthesize raw 1024-byte NTFS FILE records with valid USA Fixup.
    fn encode_resident(attr_type: u32, name_ascii: &str, value: &[u8]) -> Vec<u8> {
        let name_utf16: Vec<u16> = name_ascii.encode_utf16().collect();
        let name_offset: u16 = 24;
        let value_offset = ((name_offset as usize + name_utf16.len() * 2 + 7) & !7) as u16;
        let total_len = ((value_offset as usize + value.len() + 7) & !7) as u32;
        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&attr_type.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 0;
        buf[9] = name_utf16.len() as u8;
        buf[10..12].copy_from_slice(&name_offset.to_le_bytes());
        buf[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        buf[20..22].copy_from_slice(&value_offset.to_le_bytes());
        for (i, cu) in name_utf16.into_iter().enumerate() {
            buf[name_offset as usize + i * 2..name_offset as usize + i * 2 + 2]
                .copy_from_slice(&cu.to_le_bytes());
        }
        buf[value_offset as usize..value_offset as usize + value.len()].copy_from_slice(value);
        buf
    }

    fn encode_fname(parent_frn: u64, ns: u8, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 66 + utf16.len() * 2];
        v[0..8].copy_from_slice(&parent_frn.to_le_bytes());
        v[64] = utf16.len() as u8;
        v[65] = ns;
        for (i, cu) in utf16.into_iter().enumerate() {
            v[66 + i * 2..68 + i * 2].copy_from_slice(&cu.to_le_bytes());
        }
        encode_resident(ATTR_FILE_NAME, "", &v)
    }

    fn encode_nonresident_data(
        name_ascii: &str,
        lowest_vcn: u64,
        alloc: u64,
        logical: u64,
        attr_flags: u16,
        comp_unit: u16,
        comp_size: Option<u64>,
    ) -> Vec<u8> {
        let name_utf16: Vec<u16> = name_ascii.encode_utf16().collect();
        let name_offset: u16 = if comp_size.is_some() { 72 } else { 64 };
        let mp_offset = ((name_offset as usize + name_utf16.len() * 2 + 7) & !7) as u16;
        let total_len = ((mp_offset as usize + 8 + 7) & !7) as u32;
        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 1;
        buf[9] = name_utf16.len() as u8;
        buf[10..12].copy_from_slice(&name_offset.to_le_bytes());
        buf[12..14].copy_from_slice(&attr_flags.to_le_bytes());
        buf[16..24].copy_from_slice(&lowest_vcn.to_le_bytes());
        buf[32..34].copy_from_slice(&mp_offset.to_le_bytes());
        buf[34..36].copy_from_slice(&comp_unit.to_le_bytes());
        buf[40..48].copy_from_slice(&alloc.to_le_bytes());
        buf[48..56].copy_from_slice(&logical.to_le_bytes());
        buf[56..64].copy_from_slice(&logical.to_le_bytes());
        if let Some(cs) = comp_size {
            buf[64..72].copy_from_slice(&cs.to_le_bytes());
        }
        for (i, cu) in name_utf16.into_iter().enumerate() {
            buf[name_offset as usize + i * 2..name_offset as usize + i * 2 + 2]
                .copy_from_slice(&cu.to_le_bytes());
        }
        buf[mp_offset as usize] = 0x00; // runlist terminator
        buf
    }

    fn make_record(flags: u16, base_frn: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(FILE_RECORD_SIGNATURE);
        rec[4..6].copy_from_slice(&48u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        rec[20..22].copy_from_slice(&56u16.to_le_bytes());
        rec[22..24].copy_from_slice(&flags.to_le_bytes());
        let mut pos = 56usize;
        for a in attrs {
            rec[pos..pos + a.len()].copy_from_slice(a);
            pos += a.len();
        }
        rec[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        let used = (pos + 4) as u32;
        rec[24..28].copy_from_slice(&used.to_le_bytes());
        rec[28..32].copy_from_slice(&1024u32.to_le_bytes());
        rec[32..40].copy_from_slice(&base_frn.to_le_bytes());

        // Apply USA Fixup stamps
        let usn: u16 = 0xCAFE;
        rec[48..50].copy_from_slice(&usn.to_le_bytes());
        for s in 1..=2usize {
            let tail = s * 512 - 2;
            rec[48 + s * 2] = rec[tail];
            rec[48 + s * 2 + 1] = rec[tail + 1];
            rec[tail..tail + 2].copy_from_slice(&usn.to_le_bytes());
        }
        rec
    }

    // Build synthetic MFT image:
    // FRN 0: $MFT (system metadata, 1 MiB allocated)
    // FRN 5: Root "."
    // FRN 30: Dir "Media" (child of 5)
    // FRN 31: File "Movie.mkv" (Win32 + DOS alias + hardlink in root; compressed 500 KiB logical -> 200 KiB allocated)
    // FRN 32: Extension record for FRN 31 adding a 4 KiB named ADS ":Stream"
    // FRN 33: Cloud placeholder "OneDriveDoc.pdf" (10 MiB logical, 0 allocated, cloud reparse tag)
    // FRN 34: Orphan file whose parent FRN 777 does not exist (8 KiB allocated)
    let mut raw_records: Vec<(u64, Vec<u8>)> = vec![
        (
            0,
            make_record(
                MFT_RECORD_IN_USE,
                0,
                &[
                    encode_fname(ROOT_DIR_FRN, NAMESPACE_WIN32, "$MFT"),
                    encode_nonresident_data("", 0, 1_048_576, 1_048_576, 0, 0, None),
                ],
            ),
        ),
        (
            ROOT_DIR_FRN,
            make_record(
                MFT_RECORD_IN_USE | MFT_RECORD_IS_DIRECTORY,
                0,
                &[encode_fname(ROOT_DIR_FRN, NAMESPACE_WIN32, ".")],
            ),
        ),
        (
            30,
            make_record(
                MFT_RECORD_IN_USE | MFT_RECORD_IS_DIRECTORY,
                0,
                &[encode_fname(ROOT_DIR_FRN, NAMESPACE_WIN32, "Media")],
            ),
        ),
        (
            31,
            make_record(
                MFT_RECORD_IN_USE,
                0,
                &[
                    encode_fname(30, NAMESPACE_DOS, "MOVIE~1.MKV"),
                    encode_fname(30, NAMESPACE_WIN32, "Movie.mkv"),
                    encode_fname(ROOT_DIR_FRN, NAMESPACE_WIN32, "Movie_Link.mkv"),
                    encode_nonresident_data(
                        "",
                        0,
                        512_000,
                        500_000,
                        ATTR_FLAG_COMPRESSED,
                        4,
                        Some(200_000),
                    ),
                ],
            ),
        ),
        (
            32,
            make_record(
                MFT_RECORD_IN_USE,
                31, // extension record of FRN 31
                &[encode_nonresident_data("Stream", 0, 4_096, 2_000, 0, 0, None)],
            ),
        ),
        (
            33,
            make_record(
                MFT_RECORD_IN_USE,
                0,
                &[
                    encode_fname(30, NAMESPACE_WIN32, "OneDriveDoc.pdf"),
                    encode_nonresident_data(
                        "",
                        0,
                        10_485_760,
                        10_485_760,
                        ATTR_FLAG_COMPRESSED,
                        4,
                        Some(0),
                    ),
                    encode_resident(ATTR_REPARSE_POINT, "", &0x9000_101Au32.to_le_bytes()),
                ],
            ),
        ),
        (
            34,
            make_record(
                MFT_RECORD_IN_USE,
                0,
                &[
                    encode_fname(777, NAMESPACE_WIN32, "lost.tmp"),
                    encode_nonresident_data("", 0, 8_192, 6_000, 0, 0, None),
                ],
            ),
        ),
    ];

    let cfg = MftParseConfig {
        bytes_per_sector: 512,
        bytes_per_cluster: 4096,
        include_ads: true,
        collect_attr_list: false,
    };

    let mut parsed = Vec::new();
    for (frn, rec) in &mut raw_records {
        if let Some(p) = parse_mft_record(rec, *frn, cfg) {
            parsed.push(p);
        }
    }

    let build_cfg = MftTreeBuildConfig {
        root_name: r"C:\".into(),
        include_ntfs_metadata: true,
        path_separator: '\\',
    };
    let (mut arena, stats) = build_tree_from_mft_records(vec![parsed], 64, &build_cfg).unwrap();
    let agg = arena.aggregate(SizeMetric::Allocated);

    assert_eq!(stats.extension_records_merged, 1);
    assert_eq!(stats.hard_link_entries, 1);
    assert_eq!(stats.orphan_entries, 1);

    // Expected allocated: $MFT (1_048_576) + Movie.mkv (200_000 + 4_096 ADS) + OneDriveDoc (0) + lost.tmp (8_192)
    assert_eq!(
        agg.total_allocated_bytes,
        1_048_576 + 204_096 + 8_192
    );
    // Expected logical: $MFT (1_048_576) + Movie.mkv (500_000 + 2_000 ADS) + OneDriveDoc (10_485_760) + lost.tmp (6_000)
    assert_eq!(
        agg.total_logical_bytes,
        1_048_576 + 502_000 + 10_485_760 + 6_000
    );
    assert_eq!(agg.hard_link_duplicates, 1);

    // Verify metadata directory exists under root
    let root_children: Vec<&str> = arena
        .children(arena.root())
        .iter()
        .map(|&id| arena.name(id))
        .collect();
    assert!(root_children.contains(&NTFS_METADATA_DIR_NAME));
    assert!(root_children.contains(&"Media"));
    assert!(root_children.contains(&"Movie_Link.mkv"));

    // Verify subfolder extraction for C:\Media
    let mut media_sub = extract_subtree(&arena, &["media".into()], r"C:\Media")
        .unwrap()
        .expect("Media subtree should extract cleanly");
    let media_agg = media_sub.aggregate(SizeMetric::Allocated);
    assert_eq!(media_agg.total_allocated_bytes, 204_096);
    assert_eq!(media_agg.total_files, 2); // Movie.mkv + OneDriveDoc.pdf
}

#[test]
fn fallback_scans_relative_dot_path_accurately() {
    let cancel = Arc::new(AtomicBool::new(false));
    let opts = ScanOptions {
        engine: ScanEngineKind::ParallelFallback,
        ..ScanOptions::default()
    };
    let result = scan_path(Path::new("."), &opts, cancel, None)
        .expect("scanning relative '.' path should succeed");
    assert!(result.summary.total_files > 0, "'.' should contain files");
    assert!(result.summary.total_allocated_bytes > 0);
}

#[test]
fn mft_fixture_utf16_surrogates_resident_data_attr_list_and_corrupt_fixup() {
    use dmap_scanner::mft::parser::ATTR_ATTRIBUTE_LIST;

    fn encode_resident(attr_type: u32, payload: &[u8]) -> Vec<u8> {
        let total_len = ((24 + payload.len() + 7) & !7) as u32;
        let mut buf = vec![0u8; total_len as usize];
        buf[0..4].copy_from_slice(&attr_type.to_le_bytes());
        buf[4..8].copy_from_slice(&total_len.to_le_bytes());
        buf[8] = 0; // resident
        buf[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[20..22].copy_from_slice(&24u16.to_le_bytes());
        buf[24..24 + payload.len()].copy_from_slice(payload);
        buf
    }

    fn encode_fname(parent_frn: u64, name: &str) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let mut payload = vec![0u8; 66 + utf16.len() * 2];
        payload[0..8].copy_from_slice(&parent_frn.to_le_bytes());
        payload[64] = utf16.len() as u8;
        payload[65] = NAMESPACE_WIN32;
        for (i, cu) in utf16.into_iter().enumerate() {
            payload[66 + i * 2..66 + i * 2 + 2].copy_from_slice(&cu.to_le_bytes());
        }
        encode_resident(ATTR_FILE_NAME, &payload)
    }

    fn build_mft_rec(size: usize, flags: u16, attrs: &[Vec<u8>], corrupt_usa: bool) -> Vec<u8> {
        let sectors = size / 512;
        let usa_count = (sectors + 1) as u16;
        let first_attr = ((48 + usa_count as usize * 2 + 7) & !7) as u16;
        let mut rec = vec![0u8; size];
        rec[0..4].copy_from_slice(FILE_RECORD_SIGNATURE);
        rec[4..6].copy_from_slice(&48u16.to_le_bytes());
        rec[6..8].copy_from_slice(&usa_count.to_le_bytes());
        rec[20..22].copy_from_slice(&first_attr.to_le_bytes());
        rec[22..24].copy_from_slice(&flags.to_le_bytes());
        let mut pos = first_attr as usize;
        for a in attrs {
            rec[pos..pos + a.len()].copy_from_slice(a);
            pos += a.len();
        }
        rec[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        rec[24..28].copy_from_slice(&((pos + 4) as u32).to_le_bytes());
        rec[28..32].copy_from_slice(&(size as u32).to_le_bytes());

        let usn: u16 = 0x5A3C;
        rec[48..50].copy_from_slice(&usn.to_le_bytes());
        for s in 1..=sectors {
            let tail = s * 512 - 2;
            rec[48 + s * 2] = rec[tail];
            rec[48 + s * 2 + 1] = rec[tail + 1];
            let stamp = if corrupt_usa && s == sectors {
                usn ^ 0xFFFF
            } else {
                usn
            };
            rec[tail..tail + 2].copy_from_slice(&stamp.to_le_bytes());
        }
        rec
    }

    let cfg = MftParseConfig {
        bytes_per_sector: 512,
        bytes_per_cluster: 4096,
        include_ads: true,
        collect_attr_list: true,
    };

    // 1. Turkish + Emoji surrogate-pair filename + resident 256-byte $DATA + $ATTRIBUTE_LIST in 4096B record
    let unicode_name = "Türkçe_Rapor_ğüşiöç_📊.txt";
    let resident_payload = vec![b'A'; 256];
    let mut attr_list_entry = vec![0u8; 32];
    attr_list_entry[0..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
    attr_list_entry[4..6].copy_from_slice(&32u16.to_le_bytes());
    attr_list_entry[16..24].copy_from_slice(&99u64.to_le_bytes()); // extension FRN 99

    let mut rec_4k = build_mft_rec(
        4096,
        MFT_RECORD_IN_USE,
        &[
            encode_fname(ROOT_DIR_FRN, unicode_name),
            encode_resident(ATTR_DATA, &resident_payload),
            encode_resident(ATTR_ATTRIBUTE_LIST, &attr_list_entry),
        ],
        false,
    );
    let parsed = parse_mft_record(&mut rec_4k, 50, cfg).expect("valid 4096B record must parse");
    assert_eq!(parsed.names.len(), 1);
    assert_eq!(parsed.names[0].name, unicode_name);
    assert_eq!(parsed.logical_size, 256);
    assert_eq!(parsed.allocated_size, 0, "resident $DATA occupies 0 external clusters");
    assert!(parsed.has_attribute_list);
    assert_eq!(parsed.attr_list_entries.len(), 1);
    assert_eq!(parsed.attr_list_entries[0].target_frn, 99);

    // 2. Corrupted USA Fixup stamp at sector tail must be rejected cleanly (return None, no panic).
    let mut bad_rec = build_mft_rec(
        1024,
        MFT_RECORD_IN_USE,
        &[encode_fname(ROOT_DIR_FRN, "corrupt.bin")],
        true,
    );
    assert!(
        parse_mft_record(&mut bad_rec, 51, cfg).is_none(),
        "corrupted USA fixup stamp must reject record cleanly"
    );
}

#[test]
fn fallback_deep_nested_empty_files_excludes_and_exact_aggregation() {
    let tmp = TempTestDir::new("deep_agg");
    let deep = tmp
        .path()
        .join("a")
        .join("b")
        .join("c")
        .join("d")
        .join("e")
        .join("f");
    let empty_dir = tmp.path().join("a").join("empty_dir");
    let ignored_dir = tmp.path().join("a").join("node_modules").join("pkg");
    fs::create_dir_all(&deep).unwrap();
    fs::create_dir_all(&empty_dir).unwrap();
    fs::create_dir_all(&ignored_dir).unwrap();

    // Empty 0-byte file, normal nested files, Unicode file, and excluded files.
    fs::write(deep.join("zero.txt"), b"").unwrap();
    fs::write(deep.join("leaf_ğüşiöç.dat"), vec![1u8; 10_000]).unwrap();
    fs::write(tmp.path().join("a").join("mid.bin"), vec![2u8; 5_000]).unwrap();
    fs::write(tmp.path().join("a").join("scratch.tmp"), vec![3u8; 99_000]).unwrap();
    fs::write(ignored_dir.join("bundle.js"), vec![4u8; 250_000]).unwrap();

    let opts = ScanOptions {
        engine: ScanEngineKind::ParallelFallback,
        exclude_patterns: vec!["node_modules".into(), "*.tmp".into()],
        ..ScanOptions::default()
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let result = scan_path(tmp.path(), &opts, cancel, None).expect("deep scan should succeed");

    // Excluded files must not be present anywhere in totals.
    assert_eq!(result.summary.total_files, 3); // zero.txt, leaf_ğüşiöç.dat, mid.bin
    assert_eq!(result.summary.total_dirs, 7); // a, b, c, d, e, f, empty_dir
    assert_eq!(result.summary.total_logical_bytes, 15_000);

    // Independently verify bottom-up aggregation invariant for EVERY directory node in the arena.
    let arena = &result.arena;
    for (idx, node) in arena.nodes().iter().enumerate() {
        if !node.is_dir() {
            continue;
        }
        let id = dmap_core::NodeId(idx as u32);
        let mut sum_log = 0u64;
        let mut sum_alloc = 0u64;
        let mut sum_files = 0u32;
        let mut sum_dirs = 0u32;
        for &cid in arena.children(id) {
            let c = &arena[cid];
            if c.is_dir() {
                sum_log += c.logical_size;
                sum_alloc += c.allocated_size;
                sum_files += c.file_count;
                sum_dirs += c.dir_count + 1;
            } else {
                if !c.is_hard_link_dup() {
                    sum_log += c.logical_size;
                    sum_alloc += c.allocated_size;
                }
                sum_files += 1;
            }
        }
        assert_eq!(node.logical_size, sum_log, "logical mismatch at {}", arena.full_path_string(id));
        assert_eq!(node.allocated_size, sum_alloc, "allocated mismatch at {}", arena.full_path_string(id));
        assert_eq!(node.file_count, sum_files, "file_count mismatch at {}", arena.full_path_string(id));
        assert_eq!(node.dir_count, sum_dirs, "dir_count mismatch at {}", arena.full_path_string(id));
    }
}

#[test]
fn fallback_streams_live_top_level_entries_during_scan() {
    let tmp = TempTestDir::new("live_progress");
    fs::write(tmp.path().join("root_big.bin"), vec![1u8; 8192]).unwrap();
    fs::create_dir_all(tmp.path().join("alpha/nested")).unwrap();
    fs::create_dir_all(tmp.path().join("beta")).unwrap();
    fs::write(tmp.path().join("alpha/nested/a.dat"), vec![2u8; 20_000]).unwrap();
    fs::write(tmp.path().join("beta/b.dat"), vec![3u8; 4_000]).unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let opts = ScanOptions {
        engine: ScanEngineKind::ParallelFallback,
        progress_interval: std::time::Duration::from_millis(1),
        ..ScanOptions::default()
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let result = scan_path(tmp.path(), &opts, cancel, Some(tx)).expect("scan should succeed");
    assert_eq!(result.summary.total_logical_bytes, 32_192);

    let snapshots: Vec<_> = rx.try_iter().collect();
    assert!(!snapshots.is_empty(), "expected at least one progress snapshot");

    let final_snap = snapshots.last().unwrap();
    assert_eq!(final_snap.live_entries.len(), 3);
    assert_eq!(final_snap.logical_bytes_scanned, 32_192);

    let alpha = final_snap
        .live_entries
        .iter()
        .find(|e| e.name == "alpha")
        .expect("alpha top-level entry present");
    assert!(alpha.is_dir);
    assert_eq!(alpha.logical_size, 20_000);
    assert_eq!(alpha.file_count, 1);
    assert_eq!(alpha.dir_count, 1);
    assert_eq!(alpha.status, dmap_scanner::LiveItemStatus::Done);

    let root_big = final_snap
        .live_entries
        .iter()
        .find(|e| e.name == "root_big.bin")
        .expect("root_big.bin present");
    assert!(!root_big.is_dir);
    assert_eq!(root_big.logical_size, 8192);
    assert_eq!(root_big.status, dmap_scanner::LiveItemStatus::Done);
}
