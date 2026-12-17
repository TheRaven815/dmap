use std::fmt::Write as _;

use dmap_core::{NodeFlags, NodeId, NodeInput, TreeArena};

const ONE_MILLION: usize = 1_000_000;
/// Maximum allowed arena heap usage for 1,000,000 synthetic nodes (100 MiB).
const BUDGET_BYTES_FOR_1M_NODES: usize = 100 * 1024 * 1024;

fn build_synthetic_arena(target_nodes: usize) -> (TreeArena, NodeId) {
    let extensions = ["rs", "toml", "json", "mp4", "jpg", "png", "pdf", "dll", "exe", "log"];
    let mut arena = TreeArena::with_capacity(target_nodes);
    arena.set_path_separator('\\');

    let root = arena.add_root("C:\\", 1_700_000_000, NodeFlags::empty()).unwrap();

    // Build a realistic 2-level directory fanout (100 top dirs x 100 subdirs = 10,000 dirs)
    // and populate files across them up to `target_nodes`.
    let mut leaf_dirs = Vec::with_capacity(10_000);
    let mut name_buf = String::with_capacity(32);

    for i in 0..100 {
        name_buf.clear();
        let _ = write!(&mut name_buf, "project_{i:02}");
        let top_dir = arena
            .add_node(NodeInput::dir(root, &name_buf, 1_700_000_000, NodeFlags::empty()))
            .unwrap();
        for j in 0..100 {
            if arena.len() >= target_nodes {
                break;
            }
            name_buf.clear();
            let _ = write!(&mut name_buf, "module_{j:02}");
            let sub_dir = arena
                .add_node(NodeInput::dir(top_dir, &name_buf, 1_700_000_000, NodeFlags::empty()))
                .unwrap();
            leaf_dirs.push(sub_dir);
        }
    }

    let mut sample_file = NodeId::NONE;
    let mut file_idx: usize = 0;
    while arena.len() < target_nodes {
        let parent = leaf_dirs[file_idx % leaf_dirs.len()];
        let ext = extensions[file_idx % extensions.len()];
        name_buf.clear();
        let _ = write!(&mut name_buf, "asset_{file_idx:06}.{ext}");
        let logical = ((file_idx % 65_536) as u64 + 1) * 512;
        let allocated = logical.div_ceil(4096) * 4096;
        let id = arena
            .add_node(NodeInput::file(
                parent,
                &name_buf,
                logical,
                allocated,
                1_700_000_000 + (file_idx as i64 % 86_400),
                NodeFlags::empty(),
            ))
            .unwrap();
        if file_idx == 123_456 {
            sample_file = id;
        }
        file_idx += 1;
    }

    arena.rebuild_children_index();
    (arena, sample_file)
}

#[cfg(windows)]
fn process_working_set_bytes() -> usize {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            counters.cb,
        )
    };
    if ok != 0 {
        counters.WorkingSetSize
    } else {
        0
    }
}

#[test]
fn one_million_nodes_budget_access_and_clean_release() {
    let (arena, sample_file) = build_synthetic_arena(ONE_MILLION);
    assert_eq!(arena.len(), ONE_MILLION);

    let stats = arena.memory_stats();
    eprintln!(
        "1M nodes stats: total={:.2} MiB ({:.2} B/node) | nodes={:.2} MiB, csr={:.2} MiB, strings={:.2} MiB, exts={:.2} KiB",
        stats.total_bytes as f64 / (1024.0 * 1024.0),
        stats.bytes_per_node,
        stats.nodes_bytes as f64 / (1024.0 * 1024.0),
        stats.child_order_bytes as f64 / (1024.0 * 1024.0),
        stats.string_arena_bytes as f64 / (1024.0 * 1024.0),
        stats.extensions_bytes as f64 / 1024.0,
    );

    assert!(
        stats.total_bytes <= BUDGET_BYTES_FOR_1M_NODES,
        "arena memory {} bytes exceeded 100 MiB budget for 1M nodes",
        stats.total_bytes
    );

    // Verify exact name, extension, CSR children, and full-path reconstruction.
    assert!(sample_file.is_some());
    assert_eq!(arena.name(sample_file), "asset_123456.pdf");
    assert_eq!(arena.extension(sample_file), Some("pdf"));
    assert_eq!(
        arena.full_path_string(sample_file),
        "C:\\project_34\\module_56\\asset_123456.pdf"
    );
    assert_eq!(arena.children(arena.root()).len(), 100);
    assert_eq!(arena.extensions().len(), 10);

    #[cfg(windows)]
    let peak_rss = process_working_set_bytes();

    // Drop entire 1M-node tree in one shot without recursive drop.
    drop(arena);

    #[cfg(windows)]
    {
        let after_first_drop_rss = process_working_set_bytes();
        // Repeat allocate + drop twice to verify zero memory leak growth.
        for _ in 0..2 {
            let (temp, _) = build_synthetic_arena(ONE_MILLION);
            assert_eq!(temp.len(), ONE_MILLION);
            drop(temp);
        }
        let after_repeated_drops_rss = process_working_set_bytes();
        eprintln!(
            "Windows WorkingSet: peak={:.2} MiB, after_1st_drop={:.2} MiB, after_3_cycles={:.2} MiB",
            peak_rss as f64 / (1024.0 * 1024.0),
            after_first_drop_rss as f64 / (1024.0 * 1024.0),
            after_repeated_drops_rss as f64 / (1024.0 * 1024.0),
        );
        // After dropping 3 independent 1M-node arenas, working set must not grow unboundedly
        // (allow modest allocator slack vs peak).
        assert!(
            after_repeated_drops_rss <= peak_rss + 16 * 1024 * 1024,
            "possible memory leak: after 3 cycles RSS ({after_repeated_drops_rss}) exceeded peak ({peak_rss})"
        );
    }
}
