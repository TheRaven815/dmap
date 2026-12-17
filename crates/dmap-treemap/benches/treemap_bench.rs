use std::fmt::Write as _;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dmap_core::{NodeFlags, NodeInput, SizeMetric, TreeArena};
use dmap_treemap::{
    CushionParams, LayoutOptions, TreemapPalettePreset, TreemapRenderOptions, compute_layout,
    render_treemap,
};

fn build_100k_tree() -> TreeArena {
    let exts = ["mp4", "mkv", "iso", "zip", "rs", "dll", "png", "pdf", "log", "bin"];
    let mut arena = TreeArena::with_capacity(100_000);
    let root = arena.add_root("C:\\", 0, NodeFlags::DIRECTORY).unwrap();

    let mut dirs = Vec::with_capacity(400);
    let mut buf = String::with_capacity(32);
    for i in 0..20 {
        buf.clear();
        let _ = write!(&mut buf, "dir_{i:02}");
        let top = arena
            .add_node(NodeInput::dir(root, &buf, 0, NodeFlags::DIRECTORY))
            .unwrap();
        for j in 0..20 {
            buf.clear();
            let _ = write!(&mut buf, "sub_{j:02}");
            let sub = arena
                .add_node(NodeInput::dir(top, &buf, 0, NodeFlags::DIRECTORY))
                .unwrap();
            dirs.push(sub);
        }
    }

    for f in 0..99_500usize {
        let parent = dirs[f % dirs.len()];
        let ext = exts[f % exts.len()];
        buf.clear();
        let _ = write!(&mut buf, "file_{f:05}.{ext}");
        // Heavy-tailed distribution similar to real disks (few huge files + many small files).
        let size = if f % 500 == 0 {
            80_000_000 + (f as u64 * 1024)
        } else if f % 50 == 0 {
            4_000_000
        } else {
            ((f % 128) as u64 + 1) * 4096
        };
        arena
            .add_node(NodeInput::file(parent, &buf, size, size, 0, NodeFlags::empty()))
            .unwrap();
    }

    arena.rebuild_children_index();
    arena.aggregate(SizeMetric::Allocated);
    arena
}

fn bench_treemap(c: &mut Criterion) {
    let arena = build_100k_tree();
    let root = arena.root();

    let mut group = c.benchmark_group("dmap_treemap");
    group.sample_size(20);

    group.bench_function("layout_100k_1280x720", |b| {
        b.iter(|| {
            black_box(
                compute_layout(
                    &arena,
                    LayoutOptions {
                        width: 1280,
                        height: 720,
                        root,
                        size_metric: SizeMetric::Allocated,
                        children_presorted: true,
                        cushion: CushionParams::default(),
                    },
                    || false,
                )
                .unwrap(),
            )
        });
    });

    group.bench_function("render_cushion_100k_1280x720", |b| {
        b.iter(|| {
            black_box(
                render_treemap(
                    &arena,
                    TreemapRenderOptions {
                        width: 1280,
                        height: 720,
                        root,
                        size_metric: SizeMetric::Allocated,
                        children_presorted: true,
                        cushion: CushionParams::default(),
                        palette: TreemapPalettePreset::Default,
                        highlight_ext: None,
                        background_rgb: [18, 20, 24],
                    },
                    || false,
                )
                .unwrap(),
            )
        });
    });

    group.finish();
}

criterion_group!(benches, bench_treemap);
criterion_main!(benches);
