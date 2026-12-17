use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Cursor;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use dmap_core::{
    DiffOptions, NodeFlags, NodeInput, SearchFilter, SearchMode, SizeMetric, SnapshotMetadata,
    TreeArena, compute_snapshot_diff, execute_search, load_snapshot_from_reader,
    save_snapshot_to_writer,
};

fn build_synthetic_tree(target_nodes: usize, size_bump: u64) -> TreeArena {
    let exts = ["rs", "toml", "json", "mp4", "jpg", "png", "pdf", "dll", "exe", "log"];
    let mut arena = TreeArena::with_capacity(target_nodes);
    arena.set_path_separator('\\');
    let root = arena.add_root("C:\\", 1_700_000_000, NodeFlags::DIRECTORY).unwrap();

    let mut leaf_dirs = Vec::with_capacity(500);
    let mut name_buf = String::with_capacity(32);
    for i in 0..25 {
        name_buf.clear();
        let _ = write!(&mut name_buf, "project_{i:02}");
        let top = arena
            .add_node(NodeInput::dir(root, &name_buf, 1_700_000_000, NodeFlags::DIRECTORY))
            .unwrap();
        for j in 0..20 {
            if arena.len() >= target_nodes {
                break;
            }
            name_buf.clear();
            let _ = write!(&mut name_buf, "module_{j:02}");
            let sub = arena
                .add_node(NodeInput::dir(top, &name_buf, 1_700_000_000, NodeFlags::DIRECTORY))
                .unwrap();
            leaf_dirs.push(sub);
        }
    }

    let mut idx = 0usize;
    while arena.len() < target_nodes {
        let parent = leaf_dirs[idx % leaf_dirs.len()];
        let ext = exts[idx % exts.len()];
        name_buf.clear();
        let _ = write!(&mut name_buf, "asset_{idx:06}.{ext}");
        let logical =
            ((idx % 16_384) as u64 + 1) * 512 + if idx.is_multiple_of(17) { size_bump } else { 0 };
        let allocated = logical.div_ceil(4096) * 4096;
        arena
            .add_node(NodeInput::file(
                parent,
                &name_buf,
                logical,
                allocated,
                1_700_000_000 + (idx as i64 % 86_400),
                NodeFlags::empty(),
            ))
            .unwrap();
        idx += 1;
    }

    arena.rebuild_children_index();
    arena
}

fn bench_core_pipeline(c: &mut Criterion) {
    let mut group = c.benchmark_group("dmap_core");
    group.sample_size(20);

    // 1. Tree build (100k nodes + CSR index)
    group.throughput(Throughput::Elements(100_000));
    group.bench_function("tree_build_100k", |b| {
        b.iter(|| black_box(build_synthetic_tree(100_000, 0)));
    });

    // 2. Bottom-up aggregation + sorting + extension stats (100k nodes)
    let raw_100k = build_synthetic_tree(100_000, 0);
    group.bench_function("aggregate_100k", |b| {
        b.iter_batched(
            || raw_100k.clone(),
            |mut arena| black_box(arena.aggregate(SizeMetric::Allocated)),
            BatchSize::LargeInput,
        );
    });

    // 3. Instant search latency (substring & glob over 100k nodes)
    let mut agg_100k = raw_100k.clone();
    agg_100k.aggregate(SizeMetric::Allocated);

    let sub_filter = SearchFilter {
        query: "asset_042".into(),
        mode: SearchMode::Substring,
        ..SearchFilter::default()
    };
    group.bench_function("search_substring_100k", |b| {
        b.iter(|| black_box(execute_search(&agg_100k, &sub_filter, || false)));
    });

    let glob_filter = SearchFilter {
        query: "*_005*.mp4".into(),
        mode: SearchMode::Wildcard,
        ..SearchFilter::default()
    };
    group.bench_function("search_glob_100k", |b| {
        b.iter(|| black_box(execute_search(&agg_100k, &glob_filter, || false)));
    });

    // 4. Compressed binary snapshot save + load (50k nodes)
    let mut snap_50k = build_synthetic_tree(50_000, 0);
    snap_50k.aggregate(SizeMetric::Allocated);
    let meta = SnapshotMetadata {
        target_path: "C:\\".into(),
        ..SnapshotMetadata::default()
    };
    group.throughput(Throughput::Elements(50_000));
    group.bench_function("snapshot_save_50k", |b| {
        b.iter(|| {
            let mut buf = Vec::with_capacity(512 * 1024);
            black_box(save_snapshot_to_writer(&snap_50k, &meta, &mut buf).unwrap());
        });
    });

    let mut encoded = Vec::new();
    save_snapshot_to_writer(&snap_50k, &meta, &mut encoded).unwrap();
    group.bench_function("snapshot_load_50k", |b| {
        b.iter(|| {
            let mut cur = Cursor::new(&encoded);
            black_box(load_snapshot_from_reader(&mut cur).unwrap());
        });
    });

    // 5. Snapshot diff (50k vs 50k)
    let mut snap_50k_after = build_synthetic_tree(50_000, 4096);
    snap_50k_after.aggregate(SizeMetric::Allocated);
    group.bench_function("snapshot_diff_50k", |b| {
        b.iter(|| {
            black_box(compute_snapshot_diff(
                &snap_50k,
                &snap_50k_after,
                &DiffOptions::default(),
            ))
        });
    });

    group.finish();
}

criterion_group!(benches, bench_core_pipeline);
criterion_main!(benches);
