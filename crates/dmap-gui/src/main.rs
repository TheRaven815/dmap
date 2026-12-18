//! Desktop GUI frontend for `dmap` (built with `eframe` / `egui`).
//!
//! Launches as a Standard User with optional one-click UAC elevation (`--scan <PATH>`)
//! for maximum raw NTFS `$MFT` scanning speed on Windows.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod colors;
mod elevation;
mod file_ops;
mod format;
mod icon;
mod icons;
mod scanner_bridge;
mod search_worker;
mod settings;
mod tree_model;
mod treemap_worker;
mod update_checker;
mod ui;

use std::path::PathBuf;

use dmap_scanner::ScanEngineKind;
use eframe::egui;

use crate::app::{DmapApp, LaunchConfig};

fn main() -> eframe::Result<()> {
    dmap_core::logging::init_logging(None);
    let launch = parse_launch_args();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("dmap — Disk Space Analyzer")
            .with_icon(icon::shared_window_icon())
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([1280.0, 620.0]),
        ..Default::default()
    };

    eframe::run_native(
        "dmap",
        native_options,
        Box::new(move |cc| Ok(Box::new(DmapApp::new(cc, launch)))),
    )
}

fn parse_launch_args() -> LaunchConfig {
    let mut cfg = LaunchConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--select" => {
                if let Some(path) = args.next() {
                    cfg.initial_select_path = Some(PathBuf::from(path));
                }
            }
            "--scan" => {
                if let Some(path) = args.next() {
                    cfg.initial_scan_path = Some(PathBuf::from(path));
                }
            }
            "--open" => {
                if let Some(path) = args.next() {
                    cfg.initial_snapshot_path = Some(PathBuf::from(path));
                }
            }
            "--engine" => {
                if let Some(val) = args.next() {
                    cfg.engine = match val.to_ascii_lowercase().as_str() {
                        "mft" | "ntfs" => ScanEngineKind::NtfsMft,
                        "fallback" => ScanEngineKind::ParallelFallback,
                        _ => ScanEngineKind::Auto,
                    };
                }
            }
            other if !other.starts_with('-') => {
                let p = PathBuf::from(other);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dmap"))
                    && cfg.initial_snapshot_path.is_none()
                {
                    cfg.initial_snapshot_path = Some(p);
                } else if cfg.initial_scan_path.is_none() {
                    cfg.initial_scan_path = Some(p);
                }
            }
            _ => {}
        }
    }
    cfg
}
