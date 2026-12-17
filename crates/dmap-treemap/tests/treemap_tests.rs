use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use dmap_core::{NodeFlags, NodeId, NodeInput, SizeMetric, SortColumn, TreeArena};
use dmap_treemap::{
    CushionParams, CushionSurface, LayoutOptions, TreemapPalettePreset, TreemapRenderOptions,
    compute_layout, extension_rgb, extension_rgb_for_preset, render_treemap,
};

fn build_sample_arena() -> (TreeArena, NodeId, NodeId, NodeId, NodeId) {
    let mut arena = TreeArena::new();
    let root = arena.add_root("C:\\", 0, NodeFlags::DIRECTORY).unwrap();
    let media = arena
        .add_node(NodeInput::dir(root, "Media", 0, NodeFlags::DIRECTORY))
        .unwrap();
    let code = arena
        .add_node(NodeInput::dir(root, "Code", 0, NodeFlags::DIRECTORY))
        .unwrap();

    let movie = arena
        .add_node(NodeInput::file(media, "movie.mp4", 600_000, 600_000, 0, NodeFlags::empty()))
        .unwrap();
    arena
        .add_node(NodeInput::file(media, "clip.mkv", 300_000, 300_000, 0, NodeFlags::empty()))
        .unwrap();
    arena
        .add_node(NodeInput::file(media, "cover.png", 100_000, 100_000, 0, NodeFlags::empty()))
        .unwrap();

    let src = arena
        .add_node(NodeInput::file(code, "main.rs", 250_000, 250_000, 0, NodeFlags::empty()))
        .unwrap();
    arena
        .add_node(NodeInput::file(code, "archive.zip", 150_000, 150_000, 0, NodeFlags::empty()))
        .unwrap();
    arena
        .add_node(NodeInput::file(root, "pagefile.sys", 400_000, 400_000, 0, NodeFlags::SYSTEM))
        .unwrap();

    arena.rebuild_children_index();
    arena.aggregate(SizeMetric::Allocated);
    (arena, root, media, movie, src)
}

#[test]
fn squarified_layout_conserves_area_and_stays_in_bounds() {
    let (arena, root, _media, _movie, _src) = build_sample_arena();
    let width = 800u32;
    let height = 450u32;

    let layout = compute_layout(
        &arena,
        LayoutOptions {
            width,
            height,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
        },
        || false,
    )
    .expect("layout should succeed");

    assert!(!layout.leaves.is_empty());
    let mut sum_area = 0.0_f64;
    for leaf in &layout.leaves {
        assert!(!leaf.is_dir_frame);
        let r = leaf.rect;
        assert!(r.x >= -0.01 && r.y >= -0.01, "negative origin: {r:?}");
        assert!(r.width >= 0.0 && r.height >= 0.0, "negative size: {r:?}");
        assert!(
            r.right() <= width as f32 + 0.05 && r.bottom() <= height as f32 + 0.05,
            "out of bounds: {r:?}"
        );
        sum_area += f64::from(r.width) * f64::from(r.height);
    }

    let expected_area = f64::from(width) * f64::from(height);
    let diff = (sum_area - expected_area).abs();
    assert!(
        diff < 1.0,
        "area must be conserved: expected {expected_area}, got {sum_area} (diff={diff})"
    );
}

#[test]
fn bruls_canonical_weights_achieve_low_aspect_ratios() {
    // Classic weights from Bruls, Huizing & van Wijk (2000): [6, 6, 4, 3, 2, 2, 1] in 600x400.
    let mut arena = TreeArena::new();
    let root = arena.add_root("root", 0, NodeFlags::DIRECTORY).unwrap();
    for (i, w) in [6u64, 6, 4, 3, 2, 2, 1].into_iter().enumerate() {
        let name = format!("f{i}.bin");
        arena
            .add_node(NodeInput::file(root, &name, w * 1000, w * 1000, 0, NodeFlags::empty()))
            .unwrap();
    }
    arena.rebuild_children_index();
    arena.aggregate(SizeMetric::Allocated);

    let layout = compute_layout(
        &arena,
        LayoutOptions {
            width: 600,
            height: 400,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
        },
        || false,
    )
    .unwrap();

    assert_eq!(layout.leaves.len(), 7);
    let aspects: Vec<f32> = layout
        .leaves
        .iter()
        .map(|l| {
            let a = l.rect.width / l.rect.height;
            a.max(1.0 / a)
        })
        .collect();
    let max_aspect = aspects.iter().copied().fold(0.0_f32, f32::max);
    let avg_aspect = aspects.iter().sum::<f32>() / aspects.len() as f32;
    // In Bruls et al. (2000) Fig. 4, the final weight-1 tile has exact aspect 25/9 ≈ 2.778.
    assert!(
        max_aspect <= 2.80,
        "Bruls canonical set max aspect expected <= 2.80, got {max_aspect}"
    );
    assert!(
        avg_aspect < 1.80,
        "Bruls canonical set average aspect expected < 1.80, got {avg_aspect}"
    );
}

#[test]
fn cushion_shading_illuminates_top_left_brighter_than_bottom_right() {
    let params = CushionParams::default();
    let light = params.normalized_light();
    let surf = CushionSurface::FLAT.with_ridge(0.0, 200.0, 0.0, 200.0, params.height);

    let top_left = surf.shade_intensity(10.0, 10.0, light, params.ambient, 1.0 - params.ambient);
    let bottom_right =
        surf.shade_intensity(190.0, 190.0, light, params.ambient, 1.0 - params.ambient);
    assert!(
        top_left > bottom_right + 0.25,
        "top-left ({top_left}) should be visibly brighter than bottom-right ({bottom_right})"
    );

    // Zero ridge height produces uniform flat shading everywhere.
    let flat = CushionSurface::FLAT.with_ridge(0.0, 200.0, 0.0, 200.0, 0.0);
    let f1 = flat.shade_intensity(10.0, 10.0, light, params.ambient, 1.0 - params.ambient);
    let f2 = flat.shade_intensity(190.0, 190.0, light, params.ambient, 1.0 - params.ambient);
    assert!((f1 - f2).abs() < 1e-9);
}

#[test]
fn render_treemap_hit_buffer_covers_canvas_and_round_trips() {
    let (arena, root, media, movie, src) = build_sample_arena();
    let image = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 400,
            height: 240,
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
    .expect("render should succeed");

    assert_eq!(image.rgba.len(), 400 * 240 * 4);
    assert_eq!(image.hit_buffer.len(), 400 * 240);

    // Every pixel should belong to a valid node (no uncovered gaps when padding == 0).
    let uncovered = image.hit_buffer.iter().filter(|id| id.is_none()).count();
    assert_eq!(uncovered, 0, "expected full pixel coverage with zero gaps");

    // Center of `movie.mp4` and `main.rs` rects must hit-test back to themselves.
    for target in [movie, src] {
        let r = image
            .rect_for_node(target)
            .expect("leaf file should have recorded rect");
        let cx = (r.x + r.width * 0.5) as u32;
        let cy = (r.y + r.height * 0.5) as u32;
        assert_eq!(image.hit_test(cx, cy), Some(target));
    }

    // Parent directory `media` should also have a bounding box containing `movie`.
    let media_rect = image
        .rect_for_node(media)
        .expect("directory should have recorded bounding rect");
    let movie_rect = image.rect_for_node(movie).unwrap();
    assert!(movie_rect.x >= media_rect.x - 0.1);
    assert!(movie_rect.right() <= media_rect.right() + 0.1);
    assert!(movie_rect.y >= media_rect.y - 0.1);
    assert!(movie_rect.bottom() <= media_rect.bottom() + 0.1);
}

#[test]
fn subpixel_cutoff_handles_50k_tiny_files_quickly_and_resolves_ancestors() {
    let mut arena = TreeArena::with_capacity(50_010);
    let root = arena.add_root("D:\\", 0, NodeFlags::DIRECTORY).unwrap();
    let big_dir = arena
        .add_node(NodeInput::dir(root, "Big", 0, NodeFlags::DIRECTORY))
        .unwrap();
    let tiny_dir = arena
        .add_node(NodeInput::dir(root, "TinyCluster", 0, NodeFlags::DIRECTORY))
        .unwrap();

    arena
        .add_node(NodeInput::file(big_dir, "iso.iso", 500_000_000, 500_000_000, 0, NodeFlags::empty()))
        .unwrap();

    let mut sample_tiny_file = NodeId::NONE;
    for i in 0..50_000u32 {
        let name = format!("t{i}.txt");
        let id = arena
            .add_node(NodeInput::file(tiny_dir, &name, 1024, 4096, 0, NodeFlags::empty()))
            .unwrap();
        if i == 25_000 {
            sample_tiny_file = id;
        }
    }

    arena.rebuild_children_index();
    arena.aggregate(SizeMetric::Allocated);

    let start = Instant::now();
    let image = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 800,
            height: 400,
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
    .expect("render should complete");

    let elapsed = start.elapsed();
    assert!(
        image.stats.collapsed_subtrees >= 1,
        "tiny files tail should have been collapsed"
    );
    assert!(
        image.stats.leaf_count < 100,
        "collapsed render should emit few tiles, got {}",
        image.stats.leaf_count
    );
    assert!(
        elapsed.as_secs_f32() < 1.5,
        "sub-pixel cutoff render took too long: {elapsed:?}"
    );

    // Selecting a collapsed tiny file should resolve to its visible enclosing ancestor (`tiny_dir`).
    let (anc_rect, is_exact) = image
        .visible_rect_for_node(sample_tiny_file, &arena)
        .expect("should resolve enclosing visible ancestor");
    assert!(!is_exact);
    assert_eq!(anc_rect.node, tiny_dir);
}

#[test]
fn non_presorted_arena_still_renders_cleanly() {
    let (mut arena, root, _media, movie, _src) = build_sample_arena();
    // Simulate user sorting Directory Tree by Name ascending.
    arena.sort_children_by(SortColumn::Name, false);

    let image = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 320,
            height: 200,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: false,
            cushion: CushionParams::default(),
            palette: TreemapPalettePreset::Default,
            highlight_ext: None,
            background_rgb: [18, 20, 24],
        },
        || false,
    )
    .unwrap();

    assert!(image.rect_for_node(movie).is_some());
    assert_eq!(
        image.hit_buffer.iter().filter(|id| id.is_none()).count(),
        0
    );
}

#[test]
fn extension_highlight_dims_non_matching_files() {
    let (arena, root, _media, movie, src) = build_sample_arena();
    let mp4_ext = arena[movie].ext_id;

    let normal = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 300,
            height: 200,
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
    .unwrap();

    let highlighted = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 300,
            height: 200,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
            palette: TreemapPalettePreset::Default,
            highlight_ext: Some(mp4_ext),
            background_rgb: [18, 20, 24],
        },
        || false,
    )
    .unwrap();

    let src_rect = normal.rect_for_node(src).unwrap();
    let sx = (src_rect.x + src_rect.width * 0.5) as usize;
    let sy = (src_rect.y + src_rect.height * 0.5) as usize;
    let idx = (sy * 300 + sx) * 4;

    let normal_luma = u32::from(normal.rgba[idx])
        + u32::from(normal.rgba[idx + 1])
        + u32::from(normal.rgba[idx + 2]);
    let dimmed_luma = u32::from(highlighted.rgba[idx])
        + u32::from(highlighted.rgba[idx + 1])
        + u32::from(highlighted.rgba[idx + 2]);
    assert!(
        dimmed_luma * 2 < normal_luma,
        "non-matching tile should be strongly dimmed: normal={normal_luma}, dimmed={dimmed_luma}"
    );
}

#[test]
fn directory_padding_exposes_parent_frame_in_hit_buffer() {
    let (arena, root, media, movie, _src) = build_sample_arena();
    let cushion = CushionParams {
        padding: 3.0,
        ..CushionParams::default()
    };

    let image = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 400,
            height: 240,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion,
            palette: TreemapPalettePreset::Default,
            highlight_ext: None,
            background_rgb: [18, 20, 24],
        },
        || false,
    )
    .unwrap();

    let media_rect = image.rect_for_node(media).unwrap();
    let movie_rect = image.rect_for_node(movie).unwrap();
    assert!(movie_rect.x >= media_rect.x + 2.5);
    assert!(movie_rect.y >= media_rect.y + 2.5);

    // Top-left border pixel inside `media` padding frame hits `media`.
    let px = (media_rect.x.round() as u32 + 1).min(399);
    let py = (media_rect.y.round() as u32 + 1).min(239);
    assert_eq!(image.hit_test(px, py), Some(media));
}

#[test]
fn cancellation_aborts_render() {
    let (arena, root, _, _, _) = build_sample_arena();
    let cancelled = AtomicBool::new(true);
    let result = render_treemap(
        &arena,
        TreemapRenderOptions {
            width: 400,
            height: 240,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
            palette: TreemapPalettePreset::Default,
            highlight_ext: None,
            background_rgb: [18, 20, 24],
        },
        || cancelled.load(Ordering::Relaxed),
    );
    assert!(result.is_none());
}

#[test]
fn palette_is_deterministic_and_distinct() {
    assert_eq!(extension_rgb(Some("mp4")), extension_rgb(Some("mp4")));
    assert_ne!(extension_rgb(Some("mp4")), extension_rgb(Some("zip")));
    assert_ne!(extension_rgb(Some("rs")), extension_rgb(Some("pdf")));
    assert_eq!(
        extension_rgb(Some("custom_xyz")),
        extension_rgb(Some("custom_xyz"))
    );
}

#[test]
fn deleted_virtual_space_nodes_are_omitted_from_layout() {
    use dmap_core::{
        DriveKind, FREE_SPACE_NODE_NAME, FileSystemType, MftEligibility, SortColumn, VolumeInfo,
    };
    use std::path::PathBuf;

    let (mut arena, root, _media, _movie, _src) = build_sample_arena();
    let scanned = arena[root].allocated_size;
    let vol = VolumeInfo {
        mount_point: PathBuf::from("C:\\"),
        mount_points: vec![PathBuf::from("C:\\")],
        volume_id: None,
        device_path: Some(r"\\.\C:".into()),
        label: "OS".into(),
        fs_type: FileSystemType::Ntfs,
        drive_kind: DriveKind::Fixed,
        total_bytes: scanned * 4,
        free_bytes: scanned * 2,
        available_bytes: scanned * 2,
        cluster_size: 4096,
        mft_eligibility: MftEligibility::Eligible,
    };

    // Enable Free Space -> must appear in Treemap layout
    arena
        .sync_volume_space_nodes(&vol, true, false, SortColumn::AllocatedSize, true)
        .unwrap();
    let free_id = arena
        .children(root)
        .iter()
        .copied()
        .find(|&id| arena.name(id) == FREE_SPACE_NODE_NAME)
        .expect("[Free Space] node should exist");

    let layout_on = compute_layout(
        &arena,
        LayoutOptions {
            width: 400,
            height: 200,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
        },
        || false,
    )
    .unwrap();
    assert!(layout_on.node_rects.contains_key(&free_id));

    // Disable Free Space -> marked DELETED -> must vanish from Treemap layout while conserving 100% area
    arena
        .sync_volume_space_nodes(&vol, false, false, SortColumn::AllocatedSize, true)
        .unwrap();
    let layout_off = compute_layout(
        &arena,
        LayoutOptions {
            width: 400,
            height: 200,
            root,
            size_metric: SizeMetric::Allocated,
            children_presorted: true,
            cushion: CushionParams::default(),
        },
        || false,
    )
    .unwrap();
    assert!(!layout_off.node_rects.contains_key(&free_id));
    let total_area: f32 = layout_off
        .leaves
        .iter()
        .filter(|l| !l.is_dir_frame)
        .map(|l| l.rect.area())
        .sum();
    assert!((total_area - 400.0 * 200.0).abs() < 1.0);
}

// ── Stage 7 Property Tests ──────────────────────────────────────────────────────────────────

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi - lo))
    }
}

fn build_random_tree(seed: u64, dir_count: usize, file_count: usize, zipf: bool) -> TreeArena {
    let mut rng = Lcg(seed);
    let exts = ["mp4", "rs", "pdf", "zip", "png", "bin", "log", "iso"];
    let mut arena = TreeArena::with_capacity(dir_count + file_count + 2);
    let root = arena.add_root("R:\\", 0, NodeFlags::DIRECTORY).unwrap();

    let mut dirs = vec![root];
    for d in 0..dir_count {
        let parent = dirs[rng.range(0, dirs.len() as u64) as usize];
        let name = format!("dir_{d}");
        let id = arena
            .add_node(NodeInput::dir(parent, &name, 0, NodeFlags::DIRECTORY))
            .unwrap();
        dirs.push(id);
    }

    for f in 0..file_count {
        let parent = dirs[rng.range(0, dirs.len() as u64) as usize];
        let ext = exts[(rng.next_u64() as usize) % exts.len()];
        let name = format!("f_{f}.{ext}");
        let size = if zipf {
            // Heavy-tailed Zipf-like file size distribution (realistic disk usage).
            let exp = rng.range(10, 26);
            (1u64 << exp) + rng.range(0, 1u64 << (exp / 2))
        } else {
            rng.range(4_096, 1_000_000)
        };
        arena
            .add_node(NodeInput::file(parent, &name, size, size, 0, NodeFlags::empty()))
            .unwrap();
    }

    arena.rebuild_children_index();
    arena.aggregate(SizeMetric::Allocated);
    arena
}

#[test]
fn property_area_conservation_bounds_and_non_overlap_across_50_random_trees() {
    let canvases: [(u32, u32); 5] = [
        (1280, 720),
        (800, 600),
        (1600, 240),
        (240, 1200),
        (512, 512),
    ];

    let mut total_weighted_aspect = 0.0_f64;
    let mut total_area_weight = 0.0_f64;

    for case in 0..50u64 {
        let dir_count = (case % 15) as usize + 1;
        let file_count = ((case * 7) % 80) as usize + 8;
        let zipf = case % 2 == 0;
        let arena = build_random_tree(0xDEAD_BEEF ^ (case * 997), dir_count, file_count, zipf);
        let (w, h) = canvases[(case as usize) % canvases.len()];

        let layout = compute_layout(
            &arena,
            LayoutOptions {
                width: w,
                height: h,
                root: arena.root(),
                size_metric: SizeMetric::Allocated,
                children_presorted: true,
                cushion: CushionParams {
                    min_node_px: 0.01,
                    padding: 0.0,
                    ..CushionParams::default()
                },
            },
            || false,
        )
        .expect("layout must succeed");

        let leaves: Vec<_> = layout.leaves.iter().filter(|l| !l.is_dir_frame).collect();
        assert!(!leaves.is_empty(), "case {case}: expected non-empty leaves");

        let mut sum_area = 0.0_f64;
        for (i, leaf) in leaves.iter().enumerate() {
            let r = leaf.rect;
            assert!(
                r.x >= -0.02 && r.y >= -0.02,
                "case {case} leaf {i} negative origin: {r:?}"
            );
            assert!(
                r.width >= 0.0 && r.height >= 0.0,
                "case {case} leaf {i} negative dimensions: {r:?}"
            );
            assert!(
                r.right() <= w as f32 + 0.05 && r.bottom() <= h as f32 + 0.05,
                "case {case} leaf {i} out of bounds ({w}x{h}): {r:?}"
            );
            let area = f64::from(r.width) * f64::from(r.height);
            sum_area += area;

            if r.width > 0.5 && r.height > 0.5 {
                let aspect = f64::from(r.width.max(r.height) / r.width.min(r.height));
                total_weighted_aspect += aspect * area;
                total_area_weight += area;
            }
        }

        // 1. Area conservation: sum of leaf areas == canvas area.
        let canvas_area = f64::from(w) * f64::from(h);
        let rel_err = (sum_area - canvas_area).abs() / canvas_area;
        assert!(
            rel_err < 1e-3,
            "case {case} ({w}x{h}): area conservation violated (sum={sum_area}, expected={canvas_area}, rel_err={rel_err})"
        );

        // 2. Pairwise non-overlap check across all leaves.
        for i in 0..leaves.len() {
            let a = leaves[i].rect;
            for leaf_b in leaves.iter().skip(i + 1) {
                let b = leaf_b.rect;
                let ix = a.right().min(b.right()) - a.x.max(b.x);
                let iy = a.bottom().min(b.bottom()) - a.y.max(b.y);
                assert!(
                    ix <= 0.05 || iy <= 0.05,
                    "case {case}: overlapping leaves {a:?} and {b:?} (overlap {ix}x{iy})"
                );
            }
        }
    }

    // 3. Area-weighted average aspect ratio across all 50 diverse trees & canvases should stay well squarified.
    let avg_aspect = total_weighted_aspect / total_area_weight.max(1.0);
    assert!(
        avg_aspect < 3.0,
        "expected area-weighted average aspect ratio < 3.0 across 50 random trees, got {avg_aspect:.3}"
    );
}

#[test]
fn all_treemap_palette_presets_are_deterministic_and_distinct() {
    for preset in TreemapPalettePreset::ALL {
        let a = extension_rgb_for_preset(Some("mp4"), preset);
        let b = extension_rgb_for_preset(Some("mp4"), preset);
        assert_eq!(a, b);
        assert_ne!(
            extension_rgb_for_preset(Some("mp4"), preset),
            extension_rgb_for_preset(Some("png"), preset)
        );
        // Unknown extension hash determinism
        assert_eq!(
            extension_rgb_for_preset(Some("my_custom_ext"), preset),
            extension_rgb_for_preset(Some("my_custom_ext"), preset)
        );
    }
    // Presets themselves produce visually different themes
    assert_ne!(
        extension_rgb_for_preset(Some("mp4"), TreemapPalettePreset::Default),
        extension_rgb_for_preset(Some("mp4"), TreemapPalettePreset::Ocean)
    );
    assert_ne!(
        extension_rgb_for_preset(Some("mp4"), TreemapPalettePreset::Default),
        extension_rgb_for_preset(Some("mp4"), TreemapPalettePreset::ColorblindSafe)
    );
}
