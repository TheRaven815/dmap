//! Headless & automation command-line interface for `dmap`.
//!
//! Subcommands:
//! - `dmap-cli volumes` — list mounted drives, filesystems, and NTFS `$MFT` eligibility
//! - `dmap-cli scan <PATH>` — scan disk/folder with colorized table, CSV, JSON, `.dmap` snapshot,
//!   exclude patterns, and monitoring threshold exit codes (`0` OK, `10` WARN, `11` CRIT)
//! - `dmap-cli inspect <FILE.dmap>` — inspect or export a previously saved `.dmap` snapshot
//! - `dmap-cli diff <BEFORE.dmap> <AFTER.dmap>` — compare two snapshots and report `+GB / -GB` deltas
//! - `dmap-cli update` — check GitHub Releases for a newer version (`0` up to date, `10` available)

use std::fs::File;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use dmap_core::{
    DiffOptions, ExportMetadata, ExportOptions, ExtStat, NodeFlags, NodeId, SizeMetric, SizeUnit,
    SnapshotMetadata, TreeArena, compute_snapshot_diff, export_csv, export_diff_csv,
    export_diff_json, export_json, format_bytes_with_unit, format_count, format_iso8601_utc,
    format_signed_bytes_with_unit, load_snapshot, now_unix_secs, parse_size_input, save_snapshot,
};
use dmap_scanner::{ScanEngineKind, ScanOptions, discover_volumes, is_elevated, scan_path};
use serde::Serialize;

/// Trailing marker appended to directory names in table output (`dir\` on Windows, `dir/` elsewhere).
const DIR_SUFFIX: &str = if cfg!(windows) { "\\" } else { "/" };

const EXIT_OK: i32 = 0;
const EXIT_ERR: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_WARN: i32 = 10;
const EXIT_CRIT: i32 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Table,
    Csv,
    Json,
}

impl OutputFormat {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "table" | "text" => Some(Self::Table),
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Ansi {
    enabled: bool,
}

impl Ansi {
    fn detect(no_color: bool) -> Self {
        let env_disabled = std::env::var_os("NO_COLOR").is_some();
        let enabled = !no_color && !env_disabled && io::stdout().is_terminal();
        Self { enabled }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }
    fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }
    fn green(self, text: &str) -> String {
        self.paint("32", text)
    }
    fn yellow(self, text: &str) -> String {
        self.paint("33", text)
    }
    fn red(self, text: &str) -> String {
        self.paint("31", text)
    }
    fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }
}

fn main() {
    dmap_core::logging::init_logging(Some("warn"));

    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("volumes");

    let code = match cmd {
        "volumes" => run_volumes(&args[2..]),
        "scan" => run_scan(&args[2..]),
        "inspect" => run_inspect(&args[2..]),
        "diff" => run_diff(&args[2..]),
        "update" | "check-update" => run_update(&args[2..]),
        "--help" | "-h" | "help" => {
            print_help();
            EXIT_OK
        }
        "--version" | "-V" => {
            println!("dmap-cli {}", env!("CARGO_PKG_VERSION"));
            EXIT_OK
        }
        other => {
            eprintln!("Unknown command: '{other}'. Run `dmap-cli --help` for usage.");
            EXIT_USAGE
        }
    };

    if code != EXIT_OK {
        std::process::exit(code);
    }
}

fn print_help() {
    println!("dmap-cli {} — Ultra-fast disk space analyzer", env!("CARGO_PKG_VERSION"));
    println!();
    println!("USAGE:");
    println!("  dmap-cli volumes [OPTIONS]");
    println!("  dmap-cli scan <PATH> [OPTIONS]");
    println!("  dmap-cli inspect <FILE.dmap> [OPTIONS]");
    println!("  dmap-cli diff <BEFORE.dmap> <AFTER.dmap> [OPTIONS]");
    println!("  dmap-cli update [--format <table|json>]   Check GitHub for a newer release");
    println!("  dmap-cli --version");
    println!();
    println!("COMMON OPTIONS:");
    println!("  --format <table|csv|json>     Output format (default: table)");
    println!("  --output <FILE>               Write output to file instead of stdout");
    println!("  --unit <iec|si|win>           Size unit standard: IEC 1024 (default), SI 1000, Win 1024");
    println!("  --logical                     Use logical file size instead of allocated disk size");
    println!("  --top <N>                     Max rows shown in table/files mode (default: 20)");
    println!("  --no-color                    Disable ANSI color sequences");
    println!("  --quiet                       Suppress summary headers (ideal for scripts)");
    println!();
    println!("SCAN OPTIONS:");
    println!("  --engine <auto|mft|fallback>  Select scanning backend (default: auto)");
    println!("  --files                       Show largest individual files instead of top-level children");
    println!("  --depth <N>                   Max directory depth for CSV/JSON export");
    println!("  --exclude <PATTERN>           Exclude folder/file/glob/path (repeatable)");
    println!("  --save-snapshot <FILE.dmap>   Save compressed binary snapshot after scan");
    println!("  --no-hardlink-dedup           Disable hard-link dedup in fallback mode");
    println!("  --space-nodes                 Include [Free Space] and [Unknown / Reserved]");
    println!("  --cross-mounts                Descend into other filesystems mounted below target (Linux)");
    println!("  --threads <N>                 Override worker thread count");
    println!("  --warn-size <SIZE>            Exit 10 (WARN) if scanned total >= SIZE (e.g. 50GB)");
    println!("  --crit-size <SIZE>            Exit 11 (CRIT) if scanned total >= SIZE (e.g. 100GB)");
    println!("  --warn-used-pct <PCT>         Exit 10 (WARN) if volume used % >= PCT");
    println!("  --crit-used-pct <PCT>         Exit 11 (CRIT) if volume used % >= PCT");
    println!();
    println!("DIFF OPTIONS:");
    println!("  --min-delta <SIZE>            Ignore changes smaller than |SIZE| (default: 1B)");
    println!("  --include-files               Include individual file diffs in addition to directories");
    println!("  --max-depth <N>               Limit diff recursion depth");
    println!("  --warn-growth <SIZE>          Exit 10 (WARN) if net growth >= SIZE");
    println!("  --crit-growth <SIZE>          Exit 11 (CRIT) if net growth >= SIZE");
    println!();
    println!("EXIT CODES:");
    println!("  0 = OK   1 = Error   2 = Usage Error   10 = Warning Threshold   11 = Critical Threshold");
    println!("  update: 0 = up to date   10 = newer release available   1 = check failed");
}

// ── update ──────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct UpdateJson {
    current_version: String,
    latest_version: Option<String>,
    update_available: bool,
    release_url: Option<String>,
    error: Option<String>,
}

/// `dmap-cli update`: exits 0 when up to date, 10 when a newer release exists, 1 on error.
fn run_update(args: &[String]) -> i32 {
    use dmap_core::update::{CURRENT_VERSION, UpdateStatus, check_for_update, releases_page_url};

    let mut format = OutputFormat::Table;
    let mut no_color = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                i += 1;
                match args.get(i).and_then(|v| OutputFormat::parse(v)) {
                    Some(OutputFormat::Csv) | None => {
                        eprintln!("--format expects table or json");
                        return EXIT_USAGE;
                    }
                    Some(f) => format = f,
                }
            }
            "--no-color" => no_color = true,
            other => {
                eprintln!("Unknown option for update: '{other}'");
                return EXIT_USAGE;
            }
        }
        i += 1;
    }

    let result = check_for_update();
    let code = match &result {
        Ok(UpdateStatus::UpToDate { .. }) => EXIT_OK,
        Ok(UpdateStatus::Available(_)) => EXIT_WARN,
        Err(_) => EXIT_ERR,
    };

    if format == OutputFormat::Json {
        let mut row = UpdateJson {
            current_version: CURRENT_VERSION.into(),
            latest_version: None,
            update_available: false,
            release_url: None,
            error: None,
        };
        match &result {
            Ok(UpdateStatus::UpToDate { latest }) => row.latest_version = Some(latest.clone()),
            Ok(UpdateStatus::Available(info)) => {
                row.latest_version = Some(info.version.clone());
                row.update_available = true;
                row.release_url = Some(info.html_url.clone());
            }
            Err(e) => row.error = Some(e.to_string()),
        }
        match serde_json::to_string_pretty(&row) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("JSON error: {e}");
                return EXIT_ERR;
            }
        }
        return code;
    }

    let ansi = Ansi::detect(no_color);
    match result {
        Ok(UpdateStatus::UpToDate { latest }) => {
            println!(
                "{} dmap {CURRENT_VERSION} is up to date (latest release: {latest}).",
                ansi.green("OK")
            );
        }
        Ok(UpdateStatus::Available(info)) => {
            println!(
                "{} A new version is available: {} (you have {CURRENT_VERSION})",
                ansi.yellow("UPDATE"),
                ansi.bold(&info.version)
            );
            println!("  Download: {}", ansi.cyan(&info.html_url));
        }
        Err(e) => {
            eprintln!("{} Update check failed: {e}", ansi.red("ERROR"));
            eprintln!("  Releases: {}", ansi.dim(&releases_page_url()));
        }
    }
    code
}

// ── volumes ─────────────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct VolumeJsonRow {
    mount_point: String,
    label: String,
    fs_type: String,
    drive_kind: String,
    total_bytes: u64,
    used_bytes: u64,
    free_bytes: u64,
    used_percent: f64,
    cluster_size: u32,
    mft_status: String,
}

fn run_volumes(args: &[String]) -> i32 {
    let mut format = OutputFormat::Table;
    let mut unit = SizeUnit::BinaryIec;
    let mut no_color = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|v| OutputFormat::parse(v)) else {
                    eprintln!("--format requires table, csv, or json");
                    return EXIT_USAGE;
                };
                format = val;
            }
            "--unit" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|v| SizeUnit::parse_cli(v)) else {
                    eprintln!("--unit requires iec, si, or win");
                    return EXIT_USAGE;
                };
                unit = val;
            }
            "--no-color" => no_color = true,
            other => {
                eprintln!("Unknown option for volumes: '{other}'");
                return EXIT_USAGE;
            }
        }
        i += 1;
    }

    let ansi = Ansi::detect(no_color);
    let volumes = match discover_volumes() {
        Ok(v) => v,
        Err(err) => {
            eprintln!("Error discovering volumes: {err}");
            return EXIT_ERR;
        }
    };

    match format {
        OutputFormat::Json => {
            let rows: Vec<VolumeJsonRow> = volumes
                .iter()
                .map(|v| {
                    let used = v.used_bytes();
                    let pct = if v.total_bytes > 0 {
                        (used as f64 / v.total_bytes as f64) * 100.0
                    } else {
                        0.0
                    };
                    VolumeJsonRow {
                        mount_point: v.mount_point.display().to_string(),
                        label: v.label.clone(),
                        fs_type: v.fs_type.to_string(),
                        drive_kind: v.drive_kind.to_string(),
                        total_bytes: v.total_bytes,
                        used_bytes: used,
                        free_bytes: v.free_bytes,
                        used_percent: (pct * 100.0).round() / 100.0,
                        cluster_size: v.cluster_size,
                        mft_status: v.mft_eligibility.to_string(),
                    }
                })
                .collect();
            let doc = serde_json::json!({
                "elevated": is_elevated(),
                "volumes": rows,
            });
            println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        }
        OutputFormat::Csv => {
            println!("Mount,Label,FS,Kind,TotalBytes,UsedBytes,FreeBytes,UsedPercent,ClusterBytes,MftStatus");
            for v in &volumes {
                let used = v.used_bytes();
                let pct = if v.total_bytes > 0 {
                    (used as f64 / v.total_bytes as f64) * 100.0
                } else {
                    0.0
                };
                println!(
                    "\"{}\",\"{}\",{},{},{},{},{},{pct:.2},{},\"{}\"",
                    v.mount_point.display(),
                    v.label.replace('"', "\"\""),
                    v.fs_type,
                    v.drive_kind,
                    v.total_bytes,
                    used,
                    v.free_bytes,
                    v.cluster_size,
                    v.mft_eligibility
                );
            }
        }
        OutputFormat::Table => {
            let priv_str = if is_elevated() {
                ansi.green("Administrator (Elevated)")
            } else {
                ansi.yellow("Standard User")
            };
            println!("{} {}", ansi.bold("Privileges:"), priv_str);
            println!(
                "{:<10} {:<16} {:<8} {:<10} {:>12} {:>12} {:>7} {:>10} {:<16}",
                "Mount", "Label", "FS", "Kind", "Total", "Used", "Use%", "Cluster", "MFT Status"
            );
            println!("{}", ansi.dim(&"-".repeat(108)));
            for vol in &volumes {
                let used = vol.used_bytes();
                let pct = if vol.total_bytes > 0 {
                    (used as f64 / vol.total_bytes as f64) * 100.0
                } else {
                    0.0
                };
                let pct_txt = format!("{pct:>6.1}%");
                let pct_colored = if pct >= 90.0 {
                    ansi.red(&pct_txt)
                } else if pct >= 75.0 {
                    ansi.yellow(&pct_txt)
                } else {
                    ansi.green(&pct_txt)
                };
                println!(
                    "{:<10} {:<16} {:<8} {:<10} {:>12} {:>12} {} {:>10} {:<16}",
                    vol.mount_point.display(),
                    if vol.label.is_empty() { "-" } else { &vol.label },
                    vol.fs_type.to_string(),
                    vol.drive_kind.to_string(),
                    format_bytes_with_unit(vol.total_bytes, unit),
                    format_bytes_with_unit(used, unit),
                    pct_colored,
                    format!("{} B", vol.cluster_size),
                    vol.mft_eligibility.to_string(),
                );
            }
        }
    }

    EXIT_OK
}

// ── scan ────────────────────────────────────────────────────────────────────────────────────

fn run_scan(args: &[String]) -> i32 {
    let mut target: Option<PathBuf> = None;
    let mut options = ScanOptions::default();
    let mut top_n: usize = 20;
    let mut show_files = false;
    let mut format = OutputFormat::Table;
    let mut max_depth: Option<usize> = None;
    let mut output_file: Option<PathBuf> = None;
    let mut save_snap_path: Option<PathBuf> = None;
    let mut unit = SizeUnit::BinaryIec;
    let mut no_color = false;
    let mut quiet = false;
    let mut warn_size: Option<u64> = None;
    let mut crit_size: Option<u64> = None;
    let mut warn_used_pct: Option<f64> = None;
    let mut crit_used_pct: Option<f64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--engine" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--engine requires a value (auto|mft|fallback)");
                    return EXIT_USAGE;
                };
                options.engine = match val.to_ascii_lowercase().as_str() {
                    "auto" => ScanEngineKind::Auto,
                    "mft" => ScanEngineKind::NtfsMft,
                    "fallback" => ScanEngineKind::ParallelFallback,
                    other => {
                        eprintln!("Invalid engine '{other}'. Expected auto, mft, or fallback.");
                        return EXIT_USAGE;
                    }
                };
            }
            "--top" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--top requires a positive integer");
                    return EXIT_USAGE;
                };
                top_n = val;
            }
            "--depth" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--depth requires a non-negative integer");
                    return EXIT_USAGE;
                };
                max_depth = Some(val);
            }
            "--threads" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--threads requires a positive integer");
                    return EXIT_USAGE;
                };
                options.max_threads = Some(val);
            }
            "--format" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| OutputFormat::parse(s)) else {
                    eprintln!("--format requires table, csv, or json");
                    return EXIT_USAGE;
                };
                format = val;
            }
            "--unit" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| SizeUnit::parse_cli(s)) else {
                    eprintln!("--unit requires iec, si, or win");
                    return EXIT_USAGE;
                };
                unit = val;
            }
            "--output" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--output requires a file path");
                    return EXIT_USAGE;
                };
                output_file = Some(PathBuf::from(val));
            }
            "--save-snapshot" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--save-snapshot requires a .dmap file path");
                    return EXIT_USAGE;
                };
                save_snap_path = Some(PathBuf::from(val));
            }
            "--exclude" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--exclude requires a pattern");
                    return EXIT_USAGE;
                };
                options.exclude_patterns.push(val.clone());
            }
            "--warn-size" => {
                i += 1;
                match args.get(i).map(|s| parse_size_input(s)) {
                    Some(Ok(Some(v))) => warn_size = Some(v),
                    _ => {
                        eprintln!("--warn-size requires a size such as 50GB or 500MiB");
                        return EXIT_USAGE;
                    }
                }
            }
            "--crit-size" => {
                i += 1;
                match args.get(i).map(|s| parse_size_input(s)) {
                    Some(Ok(Some(v))) => crit_size = Some(v),
                    _ => {
                        eprintln!("--crit-size requires a size such as 100GB or 1TiB");
                        return EXIT_USAGE;
                    }
                }
            }
            "--warn-used-pct" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("--warn-used-pct requires a number (0..100)");
                    return EXIT_USAGE;
                };
                warn_used_pct = Some(val);
            }
            "--crit-used-pct" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("--crit-used-pct requires a number (0..100)");
                    return EXIT_USAGE;
                };
                crit_used_pct = Some(val);
            }
            "--files" => show_files = true,
            "--logical" => options.sort_metric = SizeMetric::Logical,
            "--no-hardlink-dedup" => options.deduplicate_hard_links = false,
            "--space-nodes" => options.include_space_nodes = true,
            "--cross-mounts" => options.cross_mount_points = true,
            "--no-color" => no_color = true,
            "--quiet" | "-q" => quiet = true,
            arg if !arg.starts_with('-') && target.is_none() => {
                target = Some(PathBuf::from(arg));
            }
            other => {
                eprintln!("Unknown option: '{other}'");
                return EXIT_USAGE;
            }
        }
        i += 1;
    }

    let target = target.unwrap_or_else(|| {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    });
    let cancel = Arc::new(AtomicBool::new(false));

    let result = match scan_path(&target, &options, cancel, None) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Scan failed: {err}");
            return EXIT_ERR;
        }
    };

    let s = &result.summary;
    if let Some(snap_path) = save_snap_path.as_deref() {
        let meta = SnapshotMetadata {
            target_path: s.target.display().to_string(),
            created_at_utc: now_unix_secs(),
            engine_used: s.engine_used.to_string(),
            dmap_version: env!("CARGO_PKG_VERSION").to_string(),
            total_logical_bytes: s.total_logical_bytes,
            total_allocated_bytes: s.total_allocated_bytes,
            total_files: s.total_files,
            total_dirs: s.total_dirs,
            hard_link_duplicates: s.hard_link_duplicates,
            access_denied_count: s.access_denied_count,
            volume: s.volume.clone(),
        };
        match save_snapshot(snap_path, &result.arena, &meta) {
            Ok(stats) => {
                if !quiet && format == OutputFormat::Table {
                    eprintln!(
                        "Snapshot saved: {} ({}, {:.1}x compression)",
                        snap_path.display(),
                        format_bytes_with_unit(stats.compressed_bytes, unit),
                        stats.compression_ratio()
                    );
                }
            }
            Err(err) => {
                eprintln!("Failed to save snapshot '{}': {err}", snap_path.display());
                return EXIT_ERR;
            }
        }
    }

    let export_meta = ExportMetadata {
        target_path: s.target.display().to_string(),
        engine_used: s.engine_used.to_string(),
        exported_at_utc: format_iso8601_utc(now_unix_secs()),
        total_allocated_bytes: s.total_allocated_bytes,
        total_logical_bytes: s.total_logical_bytes,
        total_files: s.total_files,
        total_dirs: s.total_dirs,
        hard_link_duplicates: s.hard_link_duplicates,
        access_denied_count: s.access_denied_count,
    };

    let ansi = Ansi::detect(no_color || output_file.is_some());
    if let Err(err) = emit_tree_output(
        &result.arena,
        &export_meta,
        &s.ext_stats,
        Some(s.elapsed.as_secs_f64()),
        Some((s.mft_records_used, s.mft_records_total)),
        options.sort_metric,
        unit,
        format,
        top_n,
        show_files,
        max_depth,
        options.include_space_nodes,
        output_file.as_deref(),
        ansi,
        quiet,
    ) {
        eprintln!("Output error: {err}");
        return EXIT_ERR;
    }

    // Evaluate automation monitoring thresholds (Critical takes precedence over Warning).
    let scanned_total = match options.sort_metric {
        SizeMetric::Allocated => s.total_allocated_bytes,
        SizeMetric::Logical => s.total_logical_bytes,
    };
    let vol_used_pct = s.volume.as_ref().and_then(|v| {
        (v.total_bytes > 0).then_some((v.used_bytes() as f64 / v.total_bytes as f64) * 100.0)
    });

    if let Some(crit) = crit_size
        && scanned_total >= crit
    {
        if !quiet {
            eprintln!(
                "CRITICAL: scanned size {} >= threshold {}",
                format_bytes_with_unit(scanned_total, unit),
                format_bytes_with_unit(crit, unit)
            );
        }
        return EXIT_CRIT;
    }
    if let (Some(crit_pct), Some(used_pct)) = (crit_used_pct, vol_used_pct)
        && used_pct >= crit_pct
    {
        if !quiet {
            eprintln!("CRITICAL: volume usage {used_pct:.1}% >= threshold {crit_pct:.1}%");
        }
        return EXIT_CRIT;
    }
    if let Some(warn) = warn_size
        && scanned_total >= warn
    {
        if !quiet {
            eprintln!(
                "WARNING: scanned size {} >= threshold {}",
                format_bytes_with_unit(scanned_total, unit),
                format_bytes_with_unit(warn, unit)
            );
        }
        return EXIT_WARN;
    }
    if let (Some(warn_pct), Some(used_pct)) = (warn_used_pct, vol_used_pct)
        && used_pct >= warn_pct
    {
        if !quiet {
            eprintln!("WARNING: volume usage {used_pct:.1}% >= threshold {warn_pct:.1}%");
        }
        return EXIT_WARN;
    }

    EXIT_OK
}

// ── inspect ─────────────────────────────────────────────────────────────────────────────────

fn run_inspect(args: &[String]) -> i32 {
    let mut snap_path: Option<PathBuf> = None;
    let mut top_n: usize = 20;
    let mut show_files = false;
    let mut metric = SizeMetric::Allocated;
    let mut format = OutputFormat::Table;
    let mut max_depth: Option<usize> = None;
    let mut output_file: Option<PathBuf> = None;
    let mut unit = SizeUnit::BinaryIec;
    let mut no_color = false;
    let mut quiet = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--top" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--top requires a positive integer");
                    return EXIT_USAGE;
                };
                top_n = val;
            }
            "--depth" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--depth requires a non-negative integer");
                    return EXIT_USAGE;
                };
                max_depth = Some(val);
            }
            "--format" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| OutputFormat::parse(s)) else {
                    eprintln!("--format requires table, csv, or json");
                    return EXIT_USAGE;
                };
                format = val;
            }
            "--unit" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| SizeUnit::parse_cli(s)) else {
                    eprintln!("--unit requires iec, si, or win");
                    return EXIT_USAGE;
                };
                unit = val;
            }
            "--output" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--output requires a file path");
                    return EXIT_USAGE;
                };
                output_file = Some(PathBuf::from(val));
            }
            "--files" => show_files = true,
            "--logical" => metric = SizeMetric::Logical,
            "--no-color" => no_color = true,
            "--quiet" | "-q" => quiet = true,
            arg if !arg.starts_with('-') && snap_path.is_none() => {
                snap_path = Some(PathBuf::from(arg));
            }
            other => {
                eprintln!("Unknown option for inspect: '{other}'");
                return EXIT_USAGE;
            }
        }
        i += 1;
    }

    let Some(path) = snap_path else {
        eprintln!("Usage: dmap-cli inspect <FILE.dmap> [OPTIONS]");
        return EXIT_USAGE;
    };

    let loaded = match load_snapshot(&path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to load snapshot '{}': {err}", path.display());
            return EXIT_ERR;
        }
    };

    let ext_stats = loaded.arena.recompute_ext_stats(metric);
    let m = &loaded.metadata;
    let export_meta = ExportMetadata {
        target_path: m.target_path.clone(),
        engine_used: format!("Snapshot ({})", m.engine_used),
        exported_at_utc: format_iso8601_utc(m.created_at_utc),
        total_allocated_bytes: m.total_allocated_bytes,
        total_logical_bytes: m.total_logical_bytes,
        total_files: m.total_files,
        total_dirs: m.total_dirs,
        hard_link_duplicates: m.hard_link_duplicates,
        access_denied_count: m.access_denied_count,
    };

    let ansi = Ansi::detect(no_color || output_file.is_some());
    if let Err(err) = emit_tree_output(
        &loaded.arena,
        &export_meta,
        &ext_stats,
        None,
        None,
        metric,
        unit,
        format,
        top_n,
        show_files,
        max_depth,
        false,
        output_file.as_deref(),
        ansi,
        quiet,
    ) {
        eprintln!("Output error: {err}");
        return EXIT_ERR;
    }

    EXIT_OK
}

// ── diff ────────────────────────────────────────────────────────────────────────────────────

fn run_diff(args: &[String]) -> i32 {
    let mut before_path: Option<PathBuf> = None;
    let mut after_path: Option<PathBuf> = None;
    let mut top_n: usize = 30;
    let mut min_delta: u64 = 1;
    let mut include_files = false;
    let mut max_depth: Option<usize> = None;
    let mut metric = SizeMetric::Allocated;
    let mut format = OutputFormat::Table;
    let mut output_file: Option<PathBuf> = None;
    let mut unit = SizeUnit::BinaryIec;
    let mut no_color = false;
    let mut quiet = false;
    let mut warn_growth: Option<u64> = None;
    let mut crit_growth: Option<u64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--top" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--top requires a positive integer");
                    return EXIT_USAGE;
                };
                top_n = val;
            }
            "--min-delta" => {
                i += 1;
                match args.get(i).map(|s| parse_size_input(s)) {
                    Some(Ok(Some(v))) => min_delta = v,
                    _ => {
                        eprintln!("--min-delta requires a size such as 1MB or 100KB");
                        return EXIT_USAGE;
                    }
                }
            }
            "--max-depth" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| s.parse().ok()) else {
                    eprintln!("--max-depth requires a non-negative integer");
                    return EXIT_USAGE;
                };
                max_depth = Some(val);
            }
            "--format" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| OutputFormat::parse(s)) else {
                    eprintln!("--format requires table, csv, or json");
                    return EXIT_USAGE;
                };
                format = val;
            }
            "--unit" => {
                i += 1;
                let Some(val) = args.get(i).and_then(|s| SizeUnit::parse_cli(s)) else {
                    eprintln!("--unit requires iec, si, or win");
                    return EXIT_USAGE;
                };
                unit = val;
            }
            "--output" | "-o" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("--output requires a file path");
                    return EXIT_USAGE;
                };
                output_file = Some(PathBuf::from(val));
            }
            "--warn-growth" => {
                i += 1;
                match args.get(i).map(|s| parse_size_input(s)) {
                    Some(Ok(Some(v))) => warn_growth = Some(v),
                    _ => {
                        eprintln!("--warn-growth requires a size such as 5GB");
                        return EXIT_USAGE;
                    }
                }
            }
            "--crit-growth" => {
                i += 1;
                match args.get(i).map(|s| parse_size_input(s)) {
                    Some(Ok(Some(v))) => crit_growth = Some(v),
                    _ => {
                        eprintln!("--crit-growth requires a size such as 20GB");
                        return EXIT_USAGE;
                    }
                }
            }
            "--include-files" => include_files = true,
            "--logical" => metric = SizeMetric::Logical,
            "--no-color" => no_color = true,
            "--quiet" | "-q" => quiet = true,
            arg if !arg.starts_with('-') => {
                if before_path.is_none() {
                    before_path = Some(PathBuf::from(arg));
                } else if after_path.is_none() {
                    after_path = Some(PathBuf::from(arg));
                } else {
                    eprintln!("Unexpected argument: '{arg}'");
                    return EXIT_USAGE;
                }
            }
            other => {
                eprintln!("Unknown option for diff: '{other}'");
                return EXIT_USAGE;
            }
        }
        i += 1;
    }

    let (Some(b_path), Some(a_path)) = (before_path, after_path) else {
        eprintln!("Usage: dmap-cli diff <BEFORE.dmap> <AFTER.dmap> [OPTIONS]");
        return EXIT_USAGE;
    };

    let before = match load_snapshot(&b_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to load before snapshot '{}': {err}", b_path.display());
            return EXIT_ERR;
        }
    };
    let after = match load_snapshot(&a_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to load after snapshot '{}': {err}", a_path.display());
            return EXIT_ERR;
        }
    };

    let diff = compute_snapshot_diff(
        &before.arena,
        &after.arena,
        &DiffOptions {
            metric,
            include_files,
            min_abs_delta_bytes: min_delta,
            max_depth,
            include_unchanged: false,
            case_insensitive: None,
        },
    );

    let ansi = Ansi::detect(no_color || output_file.is_some());
    let write_res: Result<(), String> = match format {
        OutputFormat::Csv => with_writer(output_file.as_deref(), |w| {
            export_diff_csv(&diff, w)
                .map(|_| ())
                .map_err(|e| e.to_string())
        }),
        OutputFormat::Json => with_writer(output_file.as_deref(), |w| {
            export_diff_json(&diff, w).map_err(|e| e.to_string())
        }),
        OutputFormat::Table => with_writer(output_file.as_deref(), |w| {
            let (before_t, after_t, net_d) = match metric {
                SizeMetric::Allocated => (
                    diff.before_allocated,
                    diff.after_allocated,
                    diff.net_delta_allocated,
                ),
                SizeMetric::Logical => (
                    diff.before_logical,
                    diff.after_logical,
                    diff.net_delta_logical,
                ),
            };

            if !quiet {
                writeln!(w, "{} {} -> {}", ansi.bold("Diff:"), b_path.display(), a_path.display())
                    .map_err(|e| e.to_string())?;
                let net_txt = format_signed_bytes_with_unit(net_d, unit);
                let net_colored = if net_d > 0 {
                    ansi.red(&net_txt)
                } else if net_d < 0 {
                    ansi.green(&net_txt)
                } else {
                    net_txt
                };
                writeln!(
                    w,
                    "{} {} -> {} ({}) | grown={} shrunk={} added={} removed={}",
                    ansi.bold("Totals:"),
                    format_bytes_with_unit(before_t, unit),
                    format_bytes_with_unit(after_t, unit),
                    net_colored,
                    diff.grown_count,
                    diff.shrunk_count,
                    diff.added_count,
                    diff.removed_count,
                )
                .map_err(|e| e.to_string())?;
                writeln!(w).map_err(|e| e.to_string())?;
            }

            writeln!(
                w,
                "{:<10} {:>13} {:>12} {:>12}  Path",
                "Status", "Delta", "Before", "After"
            )
            .map_err(|e| e.to_string())?;
            writeln!(w, "{}", ansi.dim(&"-".repeat(86))).map_err(|e| e.to_string())?;

            for entry in diff.entries.iter().take(top_n) {
                let delta = entry.delta_for(metric);
                let delta_str = format!("{:>13}", format_signed_bytes_with_unit(delta, unit));
                let status_str = format!("{:<10}", entry.status.as_str());
                let (status_c, delta_c) = if delta > 0 {
                    (ansi.red(&status_str), ansi.red(&delta_str))
                } else if delta < 0 {
                    (ansi.green(&status_str), ansi.green(&delta_str))
                } else {
                    (ansi.dim(&status_str), ansi.dim(&delta_str))
                };
                let suffix = if entry.is_dir { DIR_SUFFIX } else { "" };
                writeln!(
                    w,
                    "{} {} {:>12} {:>12}  {}{}",
                    status_c,
                    delta_c,
                    format_bytes_with_unit(entry.before_for(metric), unit),
                    format_bytes_with_unit(entry.after_for(metric), unit),
                    entry.relative_path,
                    suffix,
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(())
        }),
    };

    if let Err(err) = write_res {
        eprintln!("Diff output error: {err}");
        return EXIT_ERR;
    }

    let net_delta = match metric {
        SizeMetric::Allocated => diff.net_delta_allocated,
        SizeMetric::Logical => diff.net_delta_logical,
    };
    if net_delta > 0 {
        let growth = net_delta as u64;
        if let Some(crit) = crit_growth
            && growth >= crit
        {
            if !quiet {
                eprintln!(
                    "CRITICAL: net growth {} >= threshold {}",
                    format_bytes_with_unit(growth, unit),
                    format_bytes_with_unit(crit, unit)
                );
            }
            return EXIT_CRIT;
        }
        if let Some(warn) = warn_growth
            && growth >= warn
        {
            if !quiet {
                eprintln!(
                    "WARNING: net growth {} >= threshold {}",
                    format_bytes_with_unit(growth, unit),
                    format_bytes_with_unit(warn, unit)
                );
            }
            return EXIT_WARN;
        }
    }

    EXIT_OK
}

// ── Shared Tree Output Renderer ─────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn emit_tree_output(
    arena: &TreeArena,
    meta: &ExportMetadata,
    ext_stats: &[ExtStat],
    elapsed_secs: Option<f64>,
    mft_counts: Option<(u64, u64)>,
    metric: SizeMetric,
    unit: SizeUnit,
    format: OutputFormat,
    top_n: usize,
    show_files: bool,
    max_depth: Option<usize>,
    include_virtual: bool,
    output_file: Option<&Path>,
    ansi: Ansi,
    quiet: bool,
) -> Result<(), String> {
    match format {
        OutputFormat::Csv => with_writer(output_file, |w| {
            let opts = ExportOptions {
                root: arena.root(),
                max_depth,
                include_files: true,
                include_dirs: !show_files,
                include_virtual,
                metric,
                csv_utf8_bom: false,
                limit: None,
            };
            export_csv(arena, &opts, w)
                .map(|_| ())
                .map_err(|e| e.to_string())
        }),
        OutputFormat::Json => with_writer(output_file, |w| {
            let opts = ExportOptions {
                root: arena.root(),
                max_depth,
                include_files: true,
                include_dirs: !show_files,
                include_virtual,
                metric,
                csv_utf8_bom: false,
                limit: None,
            };
            export_json(arena, meta, ext_stats, &opts, w)
                .map(|_| ())
                .map_err(|e| e.to_string())
        }),
        OutputFormat::Table => with_writer(output_file, |w| {
            if !quiet {
                writeln!(w, "{} {}", ansi.bold("Target      :"), ansi.cyan(&meta.target_path))
                    .map_err(|e| e.to_string())?;
                writeln!(w, "{} {}", ansi.bold("Engine      :"), meta.engine_used)
                    .map_err(|e| e.to_string())?;
                if let Some(secs) = elapsed_secs {
                    let rate = if secs > 0.000_1 {
                        (meta.total_files + meta.total_dirs) as f64 / secs
                    } else {
                        0.0
                    };
                    writeln!(
                        w,
                        "{} {:.3} s ({} items/s)",
                        ansi.bold("Elapsed     :"),
                        secs,
                        format_count(rate as u64)
                    )
                    .map_err(|e| e.to_string())?;
                }
                writeln!(
                    w,
                    "{} {} allocated | {} logical | {} files, {} dirs",
                    ansi.bold("Totals      :"),
                    ansi.bold(&format_bytes_with_unit(meta.total_allocated_bytes, unit)),
                    format_bytes_with_unit(meta.total_logical_bytes, unit),
                    format_count(meta.total_files),
                    format_count(meta.total_dirs),
                )
                .map_err(|e| e.to_string())?;
                if meta.hard_link_duplicates > 0
                    || meta.access_denied_count > 0
                    || mft_counts.is_some_and(|(_, tot)| tot > 0)
                {
                    let (used, tot) = mft_counts.unwrap_or((0, 0));
                    writeln!(
                        w,
                        "{} hard_link_dups={} | access_denied={} | mft_records={}/{}",
                        ansi.bold("Diagnostics :"),
                        meta.hard_link_duplicates,
                        meta.access_denied_count,
                        used,
                        tot
                    )
                    .map_err(|e| e.to_string())?;
                }
                let mem = arena.memory_stats();
                writeln!(
                    w,
                    "{} {} ({:.1} B/node, {} nodes)",
                    ansi.bold("Arena RAM   :"),
                    format_bytes_with_unit(mem.total_bytes as u64, unit),
                    mem.bytes_per_node,
                    format_count(mem.node_count as u64),
                )
                .map_err(|e| e.to_string())?;
                writeln!(w).map_err(|e| e.to_string())?;
            }

            let denom = match metric {
                SizeMetric::Allocated => meta.total_allocated_bytes,
                SizeMetric::Logical => meta.total_logical_bytes,
            }
            .max(1);

            if show_files {
                let mut files: Vec<NodeId> = arena
                    .nodes()
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| {
                        n.is_file()
                            && !n.is_virtual()
                            && !n.flags.contains(NodeFlags::DELETED)
                    })
                    .map(|(idx, _)| NodeId(idx as u32))
                    .collect();
                files.sort_unstable_by(|&a, &b| {
                    metric
                        .node_size(&arena[b])
                        .cmp(&metric.node_size(&arena[a]))
                });

                writeln!(
                    w,
                    "{:>7}  {:<12}  {:>12}  {:>12}  Path",
                    "Pct", "Share", "Allocated", "Logical"
                )
                .map_err(|e| e.to_string())?;
                writeln!(w, "{}", ansi.dim(&"-".repeat(92))).map_err(|e| e.to_string())?;
                for &fid in files.iter().take(top_n) {
                    let n = &arena[fid];
                    let pct = (metric.node_size(n) as f64 / denom as f64) * 100.0;
                    writeln!(
                        w,
                        "{:>6.2}%  {}  {:>12}  {:>12}  {}",
                        pct,
                        render_bar(pct, 12, ansi),
                        format_bytes_with_unit(n.allocated_size, unit),
                        format_bytes_with_unit(n.logical_size, unit),
                        arena.full_path_string(fid),
                    )
                    .map_err(|e| e.to_string())?;
                }
            } else {
                let root = arena.root();
                let children = arena.children(root);
                writeln!(
                    w,
                    "{:>7}  {:<12}  {:>12}  {:>12}  {:>9}  Name",
                    "Pct", "Share", "Allocated", "Logical", "Items"
                )
                .map_err(|e| e.to_string())?;
                writeln!(w, "{}", ansi.dim(&"-".repeat(92))).map_err(|e| e.to_string())?;

                for &child_id in children.iter().take(top_n) {
                    let node = &arena[child_id];
                    if node.flags.contains(NodeFlags::DELETED) {
                        continue;
                    }
                    let val = metric.node_size(node);
                    let pct = (val as f64 / denom as f64) * 100.0;
                    let items = node.file_count as u64 + node.dir_count as u64;
                    let suffix = if node.is_dir() { DIR_SUFFIX } else { "" };
                    let name_disp = format!("{}{suffix}", arena.name(child_id));
                    let name_styled = if node.is_dir() {
                        ansi.cyan(&name_disp)
                    } else {
                        name_disp
                    };
                    writeln!(
                        w,
                        "{:>6.2}%  {}  {:>12}  {:>12}  {:>9}  {}",
                        pct,
                        render_bar(pct, 12, ansi),
                        format_bytes_with_unit(node.allocated_size, unit),
                        format_bytes_with_unit(node.logical_size, unit),
                        items,
                        name_styled,
                    )
                    .map_err(|e| e.to_string())?;
                }
            }

            if !quiet && !ext_stats.is_empty() {
                writeln!(w).map_err(|e| e.to_string())?;
                writeln!(w, "{}", ansi.bold("Top Extensions:")).map_err(|e| e.to_string())?;
                writeln!(
                    w,
                    "{:<12}  {:>7}  {:>12}  {:>12}  {:>9}",
                    "Extension", "Pct", "Allocated", "Logical", "Files"
                )
                .map_err(|e| e.to_string())?;
                writeln!(w, "{}", ansi.dim(&"-".repeat(62))).map_err(|e| e.to_string())?;
                for ext in ext_stats.iter().take(10) {
                    let label = arena
                        .extensions()
                        .resolve(ext.ext_id)
                        .map(|e| format!(".{e}"))
                        .unwrap_or_else(|| "<none>".to_string());
                    writeln!(
                        w,
                        "{:<12}  {:>6.2}%  {:>12}  {:>12}  {:>9}",
                        label,
                        ext.percentage,
                        format_bytes_with_unit(ext.allocated_size, unit),
                        format_bytes_with_unit(ext.logical_size, unit),
                        ext.file_count,
                    )
                    .map_err(|e| e.to_string())?;
                }
            }

            Ok(())
        }),
    }
}

fn render_bar(pct: f64, width: usize, ansi: Ansi) -> String {
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    let bar = format!("{}{}", "#".repeat(filled), ".".repeat(empty));
    if pct >= 50.0 {
        ansi.red(&bar)
    } else if pct >= 20.0 {
        ansi.yellow(&bar)
    } else {
        ansi.green(&bar)
    }
}

fn with_writer<F>(path: Option<&Path>, f: F) -> Result<(), String>
where
    F: FnOnce(&mut dyn Write) -> Result<(), String>,
{
    if let Some(p) = path {
        let file = File::create(p).map_err(|e| format!("failed to create '{}': {e}", p.display()))?;
        let mut bw = BufWriter::with_capacity(128 * 1024, file);
        f(&mut bw)?;
        bw.flush().map_err(|e| e.to_string())
    } else {
        let stdout = io::stdout();
        let mut handle = BufWriter::new(stdout.lock());
        f(&mut handle)?;
        handle.flush().map_err(|e| e.to_string())
    }
}
