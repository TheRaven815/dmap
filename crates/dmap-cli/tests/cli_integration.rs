//! End-to-end CLI integration tests for `dmap-cli`:
//! scan (table / CSV / JSON), exclude patterns, `.dmap` snapshot save & inspect,
//! snapshot diff, and automation threshold exit codes (`0`, `10`, `11`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct TempCliDir {
    path: PathBuf,
}

impl TempCliDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dmap_cli_test_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCliDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dmap-cli")
}

#[test]
fn cli_scan_export_snapshot_inspect_diff_and_thresholds() {
    let tmp = TempCliDir::new("e2e");
    let data_dir = tmp.path().join("workspace");
    let docs = data_dir.join("docs");
    let excluded = data_dir.join("node_modules");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&excluded).unwrap();

    fs::write(docs.join("report.pdf"), vec![0x11u8; 20_000]).unwrap();
    fs::write(docs.join("notes.txt"), vec![0x22u8; 4_000]).unwrap();
    fs::write(excluded.join("huge.js"), vec![0x33u8; 200_000]).unwrap();

    let snap_before = tmp.path().join("before.dmap");
    let snap_after = tmp.path().join("after.dmap");
    let csv_out = tmp.path().join("report.csv");

    // 1. Scan with --exclude node_modules, JSON output, and --save-snapshot
    let out = Command::new(cli_bin())
        .args([
            "scan",
            data_dir.to_str().unwrap(),
            "--engine",
            "fallback",
            "--exclude",
            "node_modules",
            "--format",
            "json",
            "--save-snapshot",
            snap_before.to_str().unwrap(),
        ])
        .output()
        .expect("run dmap-cli scan");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be valid JSON");
    assert_eq!(json["metadata"]["total_files"], 2);
    assert_eq!(json["metadata"]["total_logical_bytes"], 24_000);
    assert!(snap_before.exists());

    // 2. Inspect saved snapshot as CSV file
    let out_inspect = Command::new(cli_bin())
        .args([
            "inspect",
            snap_before.to_str().unwrap(),
            "--format",
            "csv",
            "--output",
            csv_out.to_str().unwrap(),
        ])
        .output()
        .expect("run dmap-cli inspect");
    assert_eq!(out_inspect.status.code(), Some(0));
    let csv_content = fs::read_to_string(&csv_out).unwrap();
    assert!(csv_content.contains("report.pdf"));
    assert!(!csv_content.contains("huge.js"));

    // 3. Threshold exit codes: warn (10) and crit (11)
    let out_warn = Command::new(cli_bin())
        .args([
            "scan",
            data_dir.to_str().unwrap(),
            "--engine",
            "fallback",
            "--exclude",
            "node_modules",
            "--logical",
            "--warn-size",
            "10KB",
            "--crit-size",
            "1MB",
            "--quiet",
        ])
        .output()
        .expect("run warn threshold");
    assert_eq!(out_warn.status.code(), Some(10));

    let out_crit = Command::new(cli_bin())
        .args([
            "scan",
            data_dir.to_str().unwrap(),
            "--engine",
            "fallback",
            "--exclude",
            "node_modules",
            "--logical",
            "--warn-size",
            "5KB",
            "--crit-size",
            "20KB",
            "--quiet",
        ])
        .output()
        .expect("run crit threshold");
    assert_eq!(out_crit.status.code(), Some(11));

    // 4. Grow directory and save second snapshot, then run `dmap-cli diff` with JSON + growth threshold
    fs::write(docs.join("video.mp4"), vec![0x44u8; 80_000]).unwrap();
    let out2 = Command::new(cli_bin())
        .args([
            "scan",
            data_dir.to_str().unwrap(),
            "--engine",
            "fallback",
            "--exclude",
            "node_modules",
            "--save-snapshot",
            snap_after.to_str().unwrap(),
            "--quiet",
        ])
        .output()
        .expect("run second scan");
    assert_eq!(out2.status.code(), Some(0));

    let out_diff = Command::new(cli_bin())
        .args([
            "diff",
            snap_before.to_str().unwrap(),
            snap_after.to_str().unwrap(),
            "--logical",
            "--format",
            "json",
            "--warn-growth",
            "50KB",
        ])
        .output()
        .expect("run diff");
    assert_eq!(
        out_diff.status.code(),
        Some(10),
        "expected WARN exit code 10 on +80KB growth; stderr: {}",
        String::from_utf8_lossy(&out_diff.stderr)
    );
    let diff_json: serde_json::Value =
        serde_json::from_slice(&out_diff.stdout).expect("diff stdout must be valid JSON");
    assert_eq!(diff_json["net_delta_logical"], 80_000);
    assert_eq!(diff_json["entries"][0]["relative_path"], "docs");
    assert_eq!(diff_json["entries"][0]["delta_logical"], 80_000);
}
