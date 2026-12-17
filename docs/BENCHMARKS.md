# `dmap` Performance Benchmarks & Memory Profile

Measured on `x86_64-pc-windows-msvc` with `rustc 1.100.1`, `[profile.release]` (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`).

---

## 1. Realistic Scale Memory & Peak RSS Profile (`mem_profile`)

Command:
```powershell
cargo run --release -p dmap-core --example mem_profile
```

Each node uses the flat 56-byte `#[repr(C)] Node` struct (`!needs_drop`) + 4-byte CSR child index + contiguous UTF-8 `StringArena` + interned `ExtId(u16)`:

| Scale (Nodes) | Arena Heap (MiB) | Bytes / Node | Process RSS (MiB) | Peak RSS (MiB) | Tree Build + CSR | Bottom-Up Aggregate + Sort |
|---:|---:|---:|---:|---:|---:|---:|
| **100,000** | 8.02 MiB | **84.06 B/node** | 11.67 MiB | 13.05 MiB | 9.7 ms | 2.9 ms |
| **1,000,000** | 80.11 MiB | **84.01 B/node** | 78.07 MiB | 87.17 MiB | 116.2 ms | 118.6 ms |
| **5,000,000** | 400.55 MiB | **84.00 B/node** | 372.70 MiB | 415.62 MiB | 538.1 ms | 678.2 ms |

> Target budget was `<= 100 MiB` per 1 million nodes; measured arena cost is **80.11 MiB** (**84.0 B/node**), scaling strictly linearly up to **5,000,000 nodes** at **415.6 MiB Peak RSS**.

---

## 2. Criterion Micro & Pipeline Benchmarks

Commands:
```powershell
cargo bench -p dmap-core --bench core_bench
cargo bench -p dmap-scanner --bench mft_bench
cargo bench -p dmap-treemap --bench treemap_bench
```

| Crate | Benchmark | Median Time | Throughput |
|---|---|---:|---:|
| `dmap-scanner` | `parse_16MiB_mft_stream` (16,384 × 1024 B NTFS records w/ USA Fixup) | **3.13 ms** | **4.99 GiB/s (~5,355 MB/s)** |
| `dmap-scanner` | `mft_tree_build_16k_records` (dense `Vec<u32>` FRN linking) | **2.95 ms** | **5.55 M records/s** |
| `dmap-core` | `tree_build_100k` (100k nodes + CSR index) | **8.59 ms** | **11.64 M nodes/s** |
| `dmap-core` | `aggregate_100k` (bottom-up sums + sort + ext stats) | **6.28 ms** | **15.91 M nodes/s** |
| `dmap-core` | `search_substring_100k` (case-insensitive substring) | **1.77 ms** | **56.57 M nodes/s** |
| `dmap-core` | `search_glob_100k` (wildcard `*` / `?`) | **22.80 ms** | **4.39 M nodes/s** |
| `dmap-core` | `snapshot_save_50k` (`.dmap` zlib-compressed binary) | **25.74 ms** | **1.94 M nodes/s** |
| `dmap-core` | `snapshot_load_50k` (`.dmap` validated restore + ext stats) | **7.24 ms** | **6.90 M nodes/s** |
| `dmap-core` | `snapshot_diff_50k` (directory-level diff 50k vs 50k) | **0.43 ms** | **115.20 M nodes/s** |
| `dmap-treemap` | `layout_100k_1280x720` (Squarified + sub-pixel cutoff) | **6.66 ms** | ~150 layouts/s |
| `dmap-treemap` | `render_cushion_100k_1280x720` (layout + RGBA8 shading + hit buffer) | **17.23 ms** | ~58 full frames/s |

---

## 3. Live Elevated NTFS `$MFT` vs Parallel Fallback Parity & Speed

Measured on real host NTFS volumes (elevated Administrator session, release build):

| Target | Nodes (Files + Dirs) | OS Used (`GetDiskFreeSpaceExW`) | NTFS `$MFT` Raw | Parallel Fallback | Speedup | Parity Notes |
|---|---:|---:|---:|---:|---:|---|
| **`C:\`** (475.9 GiB NTFS) | 2,550,833 | 417.6 GiB | **5.52 s** (461,984 items/s) — **416.4 GiB** | 64.85 s (39,328 items/s) — 407.5 GiB | **11.7×** | Delta explained by `System Volume Information` (7.74 GiB, Access Denied in Fallback) + `[System / NTFS Metadata]` (2.81 GiB) minus MFT-resident tiny files. |
| **`D:\`** (931.5 GiB NTFS) | 137,123 | 461.2 GiB | **1.29 s** (106,603 items/s) — **461.1 GiB** | 46.92 s (2,921 items/s) — 460.9 GiB | **36.5×** | 0.05% delta (`-237 MiB`): `[System / NTFS Metadata]` (`295.6 MiB`) vs MFT-resident files; exact hard-link parity (`330 == 330`). |
| **`C:\Users\...\GitHub`** (Subfolder) | 383,111 | — | **8.93 s** — **23.74 GiB** logical | 10.11 s — 23.71 GiB logical | **1.1×** | Exact hard-link parity (`161 == 161`) via external hard-link promotion; untouched repos match to the byte. |
