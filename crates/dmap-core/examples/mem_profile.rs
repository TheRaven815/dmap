//! Realistic scale memory & Peak RSS profiler for `dmap-core::TreeArena`.
//!
//! Run in release mode for accurate measurements:
//! ```bash
//! cargo run --release -p dmap-core --example mem_profile
//! ```

use std::fmt::Write as _;
use std::time::Instant;

use dmap_core::{NodeFlags, NodeInput, SizeMetric, TreeArena};

const SCALES: [usize; 3] = [100_000, 1_000_000, 5_000_000];

fn build_realistic_tree(target_nodes: usize) -> TreeArena {
    let exts = ["rs", "toml", "json", "mp4", "jpg", "png", "pdf", "dll", "exe", "log"];
    let mut arena = TreeArena::with_capacity(target_nodes);
    arena.set_path_separator('\\');
    let root = arena.add_root("C:\\", 1_700_000_000, NodeFlags::DIRECTORY).unwrap();

    let mut leaf_dirs = Vec::with_capacity(10_000);
    let mut name_buf = String::with_capacity(32);

    for i in 0..100 {
        name_buf.clear();
        let _ = write!(&mut name_buf, "project_{i:02}");
        let top = arena
            .add_node(NodeInput::dir(root, &name_buf, 1_700_000_000, NodeFlags::DIRECTORY))
            .unwrap();
        for j in 0..100 {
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
        let _ = write!(&mut name_buf, "asset_{idx:07}.{ext}");
        let logical = ((idx % 65_536) as u64 + 1) * 512;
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

#[cfg(windows)]
fn process_memory_bytes() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok != 0 {
        (counters.WorkingSetSize, counters.PeakWorkingSetSize)
    } else {
        (0, 0)
    }
}

#[cfg(not(windows))]
fn process_memory_bytes() -> (usize, usize) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return (0, 0);
    };
    let mut rss = 0usize;
    let mut hwm = 0usize;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
                * 1024;
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
                * 1024;
        }
    }
    (rss, hwm)
}

fn main() {
    println!("dmap-core Memory & Peak RSS Profile (Node = {} B)", std::mem::size_of::<dmap_core::Node>());
    println!(
        "{:>10} | {:>10} | {:>10} | {:>11} | {:>11} | {:>9} | {:>9}",
        "Nodes", "Arena MiB", "B/node", "RSS MiB", "Peak MiB", "Build ms", "Agg ms"
    );
    println!("{}", "-".repeat(88));

    for &scale in &SCALES {
        let t0 = Instant::now();
        let mut arena = build_realistic_tree(scale);
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let agg = arena.aggregate(SizeMetric::Allocated);
        let agg_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert!(agg.total_files > 0);

        let stats = arena.memory_stats();
        let (rss, peak) = process_memory_bytes();
        println!(
            "{:>10} | {:>10.2} | {:>10.2} | {:>11.2} | {:>11.2} | {:>9.1} | {:>9.1}",
            stats.node_count,
            stats.total_bytes as f64 / (1024.0 * 1024.0),
            stats.bytes_per_node,
            rss as f64 / (1024.0 * 1024.0),
            peak as f64 / (1024.0 * 1024.0),
            build_ms,
            agg_ms,
        );
        drop(arena);
    }
}
