use std::hint::black_box;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use dmap_scanner::mft::parser::{
    ATTR_DATA, ATTR_END, ATTR_FILE_NAME, FILE_RECORD_SIGNATURE, MFT_RECORD_IN_USE,
    MFT_RECORD_IS_DIRECTORY, MftParseConfig, NAMESPACE_WIN32, ParsedMftRecord, ROOT_DIR_FRN,
    parse_mft_record,
};
use dmap_scanner::mft::tree_builder::{MftTreeBuildConfig, build_tree_from_mft_records};

fn make_mft_record(parent_frn: u64, name: &str, is_dir: bool, logical: u64) -> [u8; 1024] {
    let mut rec = [0u8; 1024];
    rec[0..4].copy_from_slice(FILE_RECORD_SIGNATURE);
    rec[4..6].copy_from_slice(&48u16.to_le_bytes());
    rec[6..8].copy_from_slice(&3u16.to_le_bytes());
    rec[20..22].copy_from_slice(&56u16.to_le_bytes());
    let flags = if is_dir {
        MFT_RECORD_IN_USE | MFT_RECORD_IS_DIRECTORY
    } else {
        MFT_RECORD_IN_USE
    };
    rec[22..24].copy_from_slice(&flags.to_le_bytes());

    let mut pos = 56usize;

    // $FILE_NAME (resident)
    let utf16: Vec<u16> = name.encode_utf16().collect();
    let fn_payload_len = 66 + utf16.len() * 2;
    let fn_total = (24 + fn_payload_len + 7) & !7;
    rec[pos..pos + 4].copy_from_slice(&ATTR_FILE_NAME.to_le_bytes());
    rec[pos + 4..pos + 8].copy_from_slice(&(fn_total as u32).to_le_bytes());
    rec[pos + 16..pos + 20].copy_from_slice(&(fn_payload_len as u32).to_le_bytes());
    rec[pos + 20..pos + 22].copy_from_slice(&24u16.to_le_bytes());
    rec[pos + 24..pos + 32].copy_from_slice(&parent_frn.to_le_bytes());
    rec[pos + 24 + 64] = utf16.len() as u8;
    rec[pos + 24 + 65] = NAMESPACE_WIN32;
    for (i, cu) in utf16.into_iter().enumerate() {
        let off = pos + 24 + 66 + i * 2;
        rec[off..off + 2].copy_from_slice(&cu.to_le_bytes());
    }
    pos += fn_total;

    if !is_dir {
        let alloc = logical.div_ceil(4096) * 4096;
        let data_len = 72usize;
        rec[pos..pos + 4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        rec[pos + 4..pos + 8].copy_from_slice(&(data_len as u32).to_le_bytes());
        rec[pos + 8] = 1; // non-resident
        rec[pos + 32..pos + 34].copy_from_slice(&64u16.to_le_bytes());
        rec[pos + 40..pos + 48].copy_from_slice(&alloc.to_le_bytes());
        rec[pos + 48..pos + 56].copy_from_slice(&logical.to_le_bytes());
        rec[pos + 56..pos + 64].copy_from_slice(&logical.to_le_bytes());
        pos += data_len;
    }

    rec[pos..pos + 4].copy_from_slice(&ATTR_END.to_le_bytes());
    rec[24..28].copy_from_slice(&((pos + 4) as u32).to_le_bytes());
    rec[28..32].copy_from_slice(&1024u32.to_le_bytes());

    let usn: u16 = 0xBEEF;
    rec[48..50].copy_from_slice(&usn.to_le_bytes());
    for s in 1..=2usize {
        let tail = s * 512 - 2;
        rec[48 + s * 2] = rec[tail];
        rec[48 + s * 2 + 1] = rec[tail + 1];
        rec[tail..tail + 2].copy_from_slice(&usn.to_le_bytes());
    }

    rec
}

fn bench_mft_parser_and_builder(c: &mut Criterion) {
    // Prepare a 16 MiB synthetic MFT stream (16,384 × 1024-byte records).
    const NUM_RECORDS: usize = 16_384;
    let mut stream = Vec::with_capacity(NUM_RECORDS * 1024);
    for i in 0..NUM_RECORDS {
        let frn = i as u64;
        let rec = if frn == ROOT_DIR_FRN {
            make_mft_record(ROOT_DIR_FRN, ".", true, 0)
        } else if (24..224).contains(&frn) {
            make_mft_record(ROOT_DIR_FRN, &format!("Folder_{frn:04}"), true, 0)
        } else {
            let parent = 24 + (frn % 200);
            make_mft_record(parent, &format!("file_{frn:06}.bin"), false, (frn % 65_536) * 512)
        };
        stream.extend_from_slice(&rec);
    }

    let cfg = MftParseConfig {
        bytes_per_sector: 512,
        bytes_per_cluster: 4096,
        include_ads: true,
        collect_attr_list: false,
    };

    let mut group = c.benchmark_group("dmap_scanner_mft");
    group.sample_size(20);
    group.throughput(Throughput::Bytes(stream.len() as u64));

    group.bench_function("parse_16MiB_mft_stream", |b| {
        b.iter_batched(
            || stream.clone(),
            |mut raw| {
                let mut count = 0usize;
                for (idx, chunk) in raw.as_chunks_mut::<1024>().0.iter_mut().enumerate() {
                    if let Some(p) = parse_mft_record(chunk, idx as u64, cfg) {
                        black_box(p);
                        count += 1;
                    }
                }
                black_box(count)
            },
            BatchSize::LargeInput,
        );
    });

    // Pre-parse once to benchmark dense FRN -> TreeArena builder independently.
    let mut raw_copy = stream.clone();
    let parsed: Vec<ParsedMftRecord> = raw_copy
        .as_chunks_mut::<1024>()
        .0
        .iter_mut()
        .enumerate()
        .filter_map(|(idx, chunk)| parse_mft_record(chunk, idx as u64, cfg))
        .collect();
    let build_cfg = MftTreeBuildConfig {
        root_name: r"C:\".into(),
        include_ntfs_metadata: false,
        path_separator: '\\',
    };

    group.throughput(Throughput::Elements(parsed.len() as u64));
    group.bench_function("mft_tree_build_16k_records", |b| {
        b.iter_batched(
            || vec![parsed.clone()],
            |batches| {
                black_box(
                    build_tree_from_mft_records(batches, NUM_RECORDS as u64, &build_cfg).unwrap(),
                )
            },
            BatchSize::LargeInput,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_mft_parser_and_builder);
criterion_main!(benches);
