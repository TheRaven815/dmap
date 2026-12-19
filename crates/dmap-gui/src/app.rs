//! Main `eframe::App` state and 3-pane desktop orchestration for `dmap-gui`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use dmap_core::{
    DmapError, ExportMetadata, ExportOptions, ExtId, NodeId, SizeMetric, SizeUnit,
    SnapshotMetadata, SortColumn, SubtreeDelta, TreeArena, VolumeInfo, export_csv, export_json,
    format_iso8601_utc, load_snapshot, now_unix_secs, save_snapshot,
};
use dmap_scanner::{
    ScanEngineKind, ScanOptions, ScanSummary, discover_volumes, is_elevated, volume_for_path,
};
use dmap_treemap::{CushionParams, TreemapPalettePreset};
use eframe::egui::{self, Key, Margin, Stroke, ViewportCommand};
use tracing::{info, warn};

use crate::colors::{ThemeMode, ThemePalette, set_active_palette_preset};
use crate::elevation::relaunch_elevated;
use crate::file_ops::{
    ActiveDeleteJob, ActiveSubtreeRescan, DeleteBatchPlan, DeleteJobReport, DeleteMode,
    DeletePoll, SubtreeRescanPoll, copy_paths_to_clipboard, open_terminal_in_dir,
    reveal_in_explorer, show_properties_dialog,
};
use crate::format::{format_bytes, format_count, format_duration, set_active_size_unit};
use crate::icons;
use crate::scanner_bridge::{ActiveScan, ScanPoll, drop_in_background};
use crate::search_worker::SearchWorker;
use crate::settings::AppSettings;
use crate::tree_model::{
    FlatFileScope, FlatSortColumn, TreeViewModel, compute_flat_files, sort_flat_node_list,
};
use crate::treemap_worker::TreemapCache;
use crate::ui::diff_modal::{DiffModalState, show_diff_window};
use crate::ui::error_report::show_error_report_window;
use crate::ui::ext_panel::{ExtPanelState, show_ext_panel};
use crate::ui::file_actions_ui::{
    DeleteConfirmOutcome, FileCommand, PendingDeleteConfirm, show_delete_confirm_modal,
    show_delete_progress_modal, show_delete_report_modal,
};
use crate::ui::settings_modal::{SettingsData, SettingsModalState, show_settings_window};
use crate::ui::status_bar::show_status_bar;
use crate::ui::toolbar::{
    SearchBarState, find_volume_for_target, paths_equal_ignore_case, show_search_filter_bar,
    show_toolbar, show_uac_banner, show_update_banner,
};
use crate::update_checker::{InstallState, UpdateCheckState, UpdateChecker, UpdateInstaller};
use crate::ui::tree_table::{FlatViewState, MainTab, TreeScrollState, show_main_pane};
use crate::ui::treemap_pane::show_treemap_pane;

/// Short-lived status bar feedback banner for clipboard, deletion, and subtree rescan actions.
struct StatusNotice {
    text: String,
    is_error: bool,
    expires_at: Instant,
}

/// Startup configuration parsed from CLI arguments (used e.g. after UAC elevation relaunch
/// or when opening a `.dmap` snapshot directly).
#[derive(Debug, Clone, Default)]
pub struct LaunchConfig {
    /// Pre-selects a drive/folder in the toolbar without auto-starting a scan (used by UAC relaunch).
    pub initial_select_path: Option<PathBuf>,
    /// Pre-selects a drive/folder AND immediately starts scanning (explicit `--scan` CLI flag).
    pub initial_scan_path: Option<PathBuf>,
    pub initial_snapshot_path: Option<PathBuf>,
    pub engine: ScanEngineKind,
}

/// Root desktop application state.
pub struct DmapApp {
    volumes: Vec<VolumeInfo>,
    is_elevated: bool,
    target_path: String,
    engine_override: ScanEngineKind,
    size_metric: SizeMetric,
    size_unit: SizeUnit,
    theme_mode: ThemeMode,
    resolved_dark: bool,
    theme_applied: bool,
    palette_preset: TreemapPalettePreset,
    exclude_patterns: Vec<String>,
    exclude_text: String,
    settings_modal: SettingsModalState,
    diff_modal: DiffModalState,
    last_cushion_key: [u32; 9],

    // Active / completed scan state (TreeArena wrapped in Arc<RwLock<...>> for zero-copy
    // concurrent reads by background Cushion Treemap and Search workers)
    active_scan: Option<ActiveScan>,
    arena: Option<Arc<RwLock<TreeArena>>>,
    scan_summary: Option<ScanSummary>,
    scan_revision: u64,
    top_files: Vec<NodeId>,
    last_error: Option<String>,

    // View models & panel state
    active_tab: MainTab,
    tree_model: TreeViewModel,
    tree_scroll: TreeScrollState,
    selected_ext: Option<ExtId>,
    ext_panel_state: ExtPanelState,
    flat_view_state: FlatViewState,

    // Stage 5: Instant multi-criteria search & filter worker
    search_state: SearchBarState,
    search_worker: SearchWorker,

    // Stage 5: Volume special space toggles & Access Denied report modal
    show_free_space: bool,
    show_unknown_space: bool,
    error_report_open: bool,
    error_report_filter: String,

    // Stage 4: Cushion Treemap worker, parameters, and live hover state
    treemap_cache: TreemapCache,
    cushion_params: CushionParams,
    treemap_settings_open: bool,
    hovered_treemap_node: Option<NodeId>,
    treemap_context_node: Option<NodeId>,

    // Stage 6: Safe file operations, confirmation/progress modals & incremental subtree refresh
    pending_delete_confirm: Option<PendingDeleteConfirm>,
    active_delete_job: Option<ActiveDeleteJob>,
    delete_report: Option<DeleteJobReport>,
    delete_report_open: bool,
    active_subtree_rescan: Option<ActiveSubtreeRescan>,
    status_notice: Option<StatusNotice>,

    // UAC banner state
    uac_banner_dismissed: bool,
    elevation_error: Option<String>,
    pending_autostart: bool,

    // GitHub Releases update check
    update_checker: UpdateChecker,
    update_installer: UpdateInstaller,
    check_updates_on_startup: bool,
    skipped_update_version: Option<String>,
    update_banner_dismissed: bool,
}

impl DmapApp {
    pub fn new(cc: &eframe::CreationContext<'_>, launch: LaunchConfig) -> Self {
        let settings = AppSettings::load();
        set_active_size_unit(settings.size_unit);
        set_active_palette_preset(settings.palette_preset);

        let volumes = discover_volumes().unwrap_or_else(|e| {
            warn!(error = %e, "Failed to discover volumes at startup");
            Vec::new()
        });
        let elevated = is_elevated();

        let (target_path, pending_autostart) = if let Some(path) = launch.initial_scan_path {
            (path.to_string_lossy().into_owned(), true)
        } else if let Some(path) = launch.initial_select_path {
            (path.to_string_lossy().into_owned(), false)
        } else if let Some(first) = volumes.first() {
            (first.mount_point.to_string_lossy().into_owned(), false)
        } else {
            (String::new(), false)
        };

        icons::configure_fonts_and_styles(&cc.egui_ctx);

        let theme_mode = settings.theme_mode;
        let resolved_dark = theme_mode.resolve_is_dark(&cc.egui_ctx);
        let palette = ThemePalette::for_dark(resolved_dark);
        cc.egui_ctx.set_visuals(palette.apply_visuals(resolved_dark));
        let exclude_text = settings.exclude_patterns.join("\n");
        let last_cushion_key = settings.cushion_params.cache_key();

        info!(
            volumes = volumes.len(),
            elevated,
            initial_target = %target_path,
            autostart = pending_autostart,
            "Initialized dmap-gui"
        );

        let mut app = Self {
            volumes,
            is_elevated: elevated,
            target_path,
            engine_override: launch.engine,
            size_metric: settings.size_metric,
            size_unit: settings.size_unit,
            theme_mode,
            resolved_dark,
            theme_applied: true,
            palette_preset: settings.palette_preset,
            exclude_patterns: settings.exclude_patterns,
            exclude_text,
            settings_modal: SettingsModalState::default(),
            diff_modal: DiffModalState::new(),
            last_cushion_key,
            active_scan: None,
            arena: None,
            scan_summary: None,
            scan_revision: 0,
            top_files: Vec::new(),
            last_error: None,
            active_tab: MainTab::DirectoryTree,
            tree_model: TreeViewModel::new(),
            tree_scroll: TreeScrollState::default(),
            selected_ext: None,
            ext_panel_state: ExtPanelState::default(),
            flat_view_state: FlatViewState::default(),
            search_state: SearchBarState::default(),
            search_worker: SearchWorker::new(cc.egui_ctx.clone()),
            show_free_space: settings.show_free_space,
            show_unknown_space: settings.show_unknown_space,
            error_report_open: false,
            error_report_filter: String::new(),
            treemap_cache: TreemapCache::new(cc.egui_ctx.clone()),
            cushion_params: settings.cushion_params,
            treemap_settings_open: false,
            hovered_treemap_node: None,
            treemap_context_node: None,
            pending_delete_confirm: None,
            active_delete_job: None,
            delete_report: None,
            delete_report_open: false,
            active_subtree_rescan: None,
            status_notice: None,
            uac_banner_dismissed: false,
            elevation_error: None,
            pending_autostart,
            update_checker: UpdateChecker::new(cc.egui_ctx.clone()),
            update_installer: UpdateInstaller::new(cc.egui_ctx.clone()),
            check_updates_on_startup: settings.check_updates_on_startup,
            skipped_update_version: settings.skipped_update_version,
            update_banner_dismissed: false,
        };

        if let Some(snap_path) = launch.initial_snapshot_path {
            app.load_snapshot_from_path(&snap_path);
        }

        if app.check_updates_on_startup {
            app.update_checker.start(false);
        }

        app
    }

    fn persist_settings(&self) {
        let s = AppSettings {
            theme_mode: self.theme_mode,
            size_unit: self.size_unit,
            size_metric: self.size_metric,
            palette_preset: self.palette_preset,
            cushion_params: self.cushion_params,
            exclude_patterns: self.exclude_patterns.clone(),
            show_free_space: self.show_free_space,
            show_unknown_space: self.show_unknown_space,
            check_updates_on_startup: self.check_updates_on_startup,
            skipped_update_version: self.skipped_update_version.clone(),
        };
        if let Err(err) = s.save() {
            warn!(error = %err, "Failed to persist settings.json");
        }
    }

    fn export_current_csv(&mut self) {
        let Some(arena_arc) = self.arena.as_ref() else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Tarama Sonuçlarını CSV Olarak Dışa Aktar")
            .set_file_name("dmap-export.csv")
            .add_filter("CSV (Excel)", &["csv"])
            .save_file()
        else {
            return;
        };

        let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
        let opts = ExportOptions {
            root: self.tree_model.root_node(),
            metric: self.size_metric,
            include_virtual: self.show_free_space || self.show_unknown_space,
            ..ExportOptions::default()
        };
        let res = std::fs::File::create(&path)
            .map_err(|e| DmapError::io(&path, e))
            .and_then(|f| export_csv(&guard, &opts, std::io::BufWriter::with_capacity(128 * 1024, f)));
        drop(guard);

        match res {
            Ok(rows) => {
                self.set_status_notice(
                    format!(
                        "{} {} satır CSV olarak dışa aktarıldı: {}",
                        icons::FILE_CSV,
                        format_count(rows as u64),
                        path.display()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_status_notice(
                    format!("{} CSV dışa aktarma hatası: {err}", icons::WARNING),
                    true,
                );
            }
        }
    }

    fn export_current_json(&mut self) {
        let Some(arena_arc) = self.arena.as_ref() else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Tarama Sonuçlarını JSON Olarak Dışa Aktar")
            .set_file_name("dmap-export.json")
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };

        let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
        let (meta, ext_stats) = if let Some(s) = self.scan_summary.as_ref() {
            (
                ExportMetadata {
                    target_path: s.target.display().to_string(),
                    engine_used: s.engine_used.to_string(),
                    exported_at_utc: format_iso8601_utc(now_unix_secs()),
                    total_allocated_bytes: s.total_allocated_bytes,
                    total_logical_bytes: s.total_logical_bytes,
                    total_files: s.total_files,
                    total_dirs: s.total_dirs,
                    hard_link_duplicates: s.hard_link_duplicates,
                    access_denied_count: s.access_denied_count,
                },
                s.ext_stats.clone(),
            )
        } else {
            (
                ExportMetadata {
                    target_path: self.target_path.clone(),
                    exported_at_utc: format_iso8601_utc(now_unix_secs()),
                    ..ExportMetadata::default()
                },
                Vec::new(),
            )
        };
        let opts = ExportOptions {
            root: self.tree_model.root_node(),
            metric: self.size_metric,
            include_virtual: self.show_free_space || self.show_unknown_space,
            ..ExportOptions::default()
        };
        let res = std::fs::File::create(&path)
            .map_err(|e| DmapError::io(&path, e))
            .and_then(|f| {
                export_json(
                    &guard,
                    &meta,
                    &ext_stats,
                    &opts,
                    std::io::BufWriter::with_capacity(128 * 1024, f),
                )
            });
        drop(guard);

        match res {
            Ok(rows) => {
                self.set_status_notice(
                    format!(
                        "{} {} kayıt JSON olarak dışa aktarıldı: {}",
                        icons::FILE_CODE,
                        format_count(rows as u64),
                        path.display()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_status_notice(
                    format!("{} JSON dışa aktarma hatası: {err}", icons::WARNING),
                    true,
                );
            }
        }
    }

    fn save_current_snapshot(&mut self) {
        let Some(arena_arc) = self.arena.as_ref() else {
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_title("Tarama Anlık Görüntüsünü (.dmap) Kaydet")
            .set_file_name("scan.dmap")
            .add_filter("dmap Snapshot", &["dmap"])
            .save_file()
        else {
            return;
        };

        let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
        let meta = if let Some(s) = self.scan_summary.as_ref() {
            SnapshotMetadata {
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
            }
        } else {
            SnapshotMetadata {
                target_path: self.target_path.clone(),
                created_at_utc: now_unix_secs(),
                dmap_version: env!("CARGO_PKG_VERSION").to_string(),
                ..SnapshotMetadata::default()
            }
        };
        let res = save_snapshot(&path, &guard, &meta);
        drop(guard);

        match res {
            Ok(stats) => {
                self.set_status_notice(
                    format!(
                        "{} Snapshot kaydedildi: {} ({}, {:.1}x sıkıştırma)",
                        icons::FLOPPY_DISK,
                        path.display(),
                        format_bytes(stats.compressed_bytes),
                        stats.compression_ratio()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_status_notice(
                    format!("{} Snapshot kaydetme hatası: {err}", icons::WARNING),
                    true,
                );
            }
        }
    }

    fn open_snapshot_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Kaydedilmiş Snapshot (.dmap) Aç")
            .add_filter("dmap Snapshot", &["dmap"])
            .pick_file()
        {
            self.load_snapshot_from_path(&path);
        }
    }

    fn load_snapshot_from_path(&mut self, path: &std::path::Path) {
        let started = Instant::now();
        match load_snapshot(path) {
            Ok(loaded) => {
                self.treemap_cache.clear();
                self.search_worker.clear();
                let top_files = compute_flat_files(
                    &loaded.arena,
                    self.flat_view_state.scope.limit(),
                    self.size_metric.into(),
                    true,
                    None,
                );
                let ext_stats = loaded.arena.recompute_ext_stats(self.size_metric);
                let summary = ScanSummary {
                    target: PathBuf::from(&loaded.metadata.target_path),
                    engine_used: ScanEngineKind::Auto,
                    volume: loaded.metadata.volume.clone(),
                    elapsed: started.elapsed(),
                    total_logical_bytes: loaded.metadata.total_logical_bytes,
                    total_allocated_bytes: loaded.metadata.total_allocated_bytes,
                    total_files: loaded.metadata.total_files,
                    total_dirs: loaded.metadata.total_dirs,
                    hard_link_duplicates: loaded.metadata.hard_link_duplicates,
                    access_denied_count: loaded.metadata.access_denied_count,
                    access_denied_paths: Vec::new(),
                    mft_records_total: 0,
                    mft_records_used: 0,
                    ext_stats,
                };
                self.target_path = loaded.metadata.target_path;
                self.tree_model
                    .reset_for_arena(&loaded.arena, self.size_metric);
                if let Some(old) = self.arena.replace(Arc::new(RwLock::new(loaded.arena))) {
                    drop_in_background(old);
                }
                if let Some(old_s) = self.scan_summary.replace(summary) {
                    drop_in_background(old_s);
                }
                self.top_files = top_files;
                self.selected_ext = None;
                self.flat_view_state.filter_by_selected_ext = false;
                self.hovered_treemap_node = None;
                self.last_error = None;
                self.scan_revision = self.scan_revision.wrapping_add(1);
                self.set_status_notice(
                    format!(
                        "{} Snapshot açıldı: {} ({})",
                        icons::FOLDER_OPEN,
                        path.display(),
                        format_duration(started.elapsed())
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_status_notice(
                    format!("{} Snapshot açılamadı: {err}", icons::WARNING),
                    true,
                );
            }
        }
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let trimmed = self.target_path.trim();
        if trimmed.is_empty() {
            return;
        }
        let target = PathBuf::from(trimmed);
        self.last_error = None;
        self.elevation_error = None;

        if let Some(mut prev) = self.active_scan.take() {
            prev.request_cancel();
        }
        if let Some(mut prev_sub) = self.active_subtree_rescan.take() {
            prev_sub.request_cancel();
        }
        self.pending_delete_confirm = None;
        self.treemap_context_node = None;
        self.active_tab = MainTab::DirectoryTree;

        let options = ScanOptions {
            engine: self.engine_override,
            sort_metric: self.size_metric,
            include_space_nodes: false,
            // Keep NTFS internals ($MFT, $LogFile, orphans) out of the tree: they are not real
            // paths and must never look deletable.
            include_ntfs_metadata: false,
            exclude_patterns: self.exclude_patterns.clone(),
            ..ScanOptions::default()
        };

        info!(target = %target.display(), engine = %options.engine, "Starting GUI scan");
        self.active_scan = Some(ActiveScan::start(target, options, ctx.clone()));
    }

    fn poll_active_scan(&mut self, ctx: &egui::Context) {
        let Some(scan) = self.active_scan.as_mut() else {
            return;
        };

        match scan.poll() {
            ScanPoll::Running => {}
            ScanPoll::Finished(boxed) => {
                self.active_scan = None;
                match *boxed {
                    Ok(completed) => {
                        self.treemap_cache.clear();
                        self.search_worker.clear();
                        if let Some(old_arena) =
                            self.arena.replace(Arc::new(RwLock::new(completed.result.arena)))
                        {
                            drop_in_background(old_arena);
                        }
                        if let Some(old_summary) =
                            self.scan_summary.replace(completed.result.summary)
                        {
                            drop_in_background(old_summary);
                        }
                        self.scan_revision = self.scan_revision.wrapping_add(1);
                        self.top_files = completed.top_files;
                        self.selected_ext = None;
                        self.flat_view_state.filter_by_selected_ext = false;
                        self.flat_view_state.scope = FlatFileScope::Top1000;
                        self.flat_view_state.sort_col = self.size_metric.into();
                        self.flat_view_state.sort_desc = true;
                        self.hovered_treemap_node = None;
                        self.last_error = None;

                        if self.show_free_space || self.show_unknown_space {
                            self.sync_space_nodes_on_arena();
                        }

                        if let Some(arena_arc) = self.arena.as_ref() {
                            let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                            self.tree_model.reset_for_arena(&guard, self.size_metric);
                        }

                        if self.search_state.is_any_active() {
                            self.dispatch_search(ctx, true);
                        }
                    }
                    Err(DmapError::ScanCancelled) => {
                        self.last_error =
                            Some("Tarama kullanıcı tarafından durduruldu.".to_string());
                    }
                    Err(err) => {
                        warn!(error = %err, "Scan failed");
                        self.last_error = Some(err.to_string());
                    }
                }
            }
        }
    }

    fn can_show_space_nodes(&self) -> bool {
        let Some(summary) = self.scan_summary.as_ref() else {
            return false;
        };
        let Some(vol) = summary.volume.as_ref() else {
            return false;
        };
        paths_equal_ignore_case(
            &summary.target.to_string_lossy(),
            &vol.mount_point.to_string_lossy(),
        )
    }

    fn sync_space_nodes_on_arena(&mut self) {
        if !self.can_show_space_nodes() {
            return;
        }
        let Some(vol) = self.scan_summary.as_ref().and_then(|s| s.volume.clone()) else {
            return;
        };
        let Some(arena_arc) = self.arena.as_ref() else {
            return;
        };

        self.treemap_cache.abort_in_flight();
        self.search_worker.abort_in_flight();

        let sort_col = self.tree_model.sort_column();
        let sort_desc = self.tree_model.sort_descending();
        {
            let mut guard = arena_arc.write().unwrap_or_else(|e| e.into_inner());
            if let Err(err) = guard.sync_volume_space_nodes(
                &vol,
                self.show_free_space,
                self.show_unknown_space,
                sort_col,
                sort_desc,
            ) {
                warn!(error = %err, "Failed to sync volume space nodes");
                return;
            }
            self.tree_model.rebuild_visible_rows(&guard);
        }
        self.scan_revision = self.scan_revision.wrapping_add(1);
    }

    fn apply_size_metric_change(&mut self, metric: SizeMetric, ctx: &egui::Context) {
        self.size_metric = metric;
        self.flat_view_state.sort_col = metric.into();
        self.flat_view_state.sort_desc = true;
        self.flat_view_state.search_sort_col = metric.into();
        self.flat_view_state.search_sort_desc = true;

        if let Some(arena_arc) = self.arena.as_ref() {
            self.treemap_cache.abort_in_flight();
            self.search_worker.abort_in_flight();
            {
                let mut guard = arena_arc.write().unwrap_or_else(|e| e.into_inner());
                self.tree_model.set_sort(metric.into(), true, &mut guard);
                let ext_filter = if self.flat_view_state.filter_by_selected_ext {
                    self.selected_ext
                } else {
                    None
                };
                self.top_files = compute_flat_files(
                    &guard,
                    self.flat_view_state.scope.limit(),
                    self.flat_view_state.sort_col,
                    self.flat_view_state.sort_desc,
                    ext_filter,
                );
            }
            self.scan_revision = self.scan_revision.wrapping_add(1);
        }

        if let Some(summary) = self.scan_summary.as_mut() {
            summary.ext_stats.sort_unstable_by(|a, b| {
                let primary = match metric {
                    SizeMetric::Allocated => b.allocated_size.cmp(&a.allocated_size),
                    SizeMetric::Logical => b.logical_size.cmp(&a.logical_size),
                };
                primary
                    .then_with(|| b.file_count.cmp(&a.file_count))
                    .then_with(|| a.ext_id.cmp(&b.ext_id))
            });
        }

        if self.search_state.is_any_active() {
            self.dispatch_search(ctx, true);
        }
    }

    fn apply_tree_sort_click(&mut self, col: SortColumn) {
        if let Some(arena_arc) = self.arena.as_ref() {
            self.treemap_cache.abort_in_flight();
            self.search_worker.abort_in_flight();
            let mut guard = arena_arc.write().unwrap_or_else(|e| e.into_inner());
            self.tree_model.toggle_or_set_sort(col, &mut guard);
            self.scan_revision = self.scan_revision.wrapping_add(1);
        }
    }

    fn rebuild_flat_files(&mut self) {
        let Some(arena_arc) = self.arena.as_ref() else {
            self.top_files.clear();
            return;
        };
        let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
        let ext_filter = if self.flat_view_state.filter_by_selected_ext {
            self.selected_ext
        } else {
            None
        };
        self.top_files = compute_flat_files(
            &guard,
            self.flat_view_state.scope.limit(),
            self.flat_view_state.sort_col,
            self.flat_view_state.sort_desc,
            ext_filter,
        );
    }

    fn apply_flat_sort_click(&mut self, col: FlatSortColumn) {
        if self.flat_view_state.sort_col == col {
            self.flat_view_state.sort_desc = !self.flat_view_state.sort_desc;
        } else {
            self.flat_view_state.sort_col = col;
            self.flat_view_state.sort_desc =
                !matches!(col, FlatSortColumn::Name | FlatSortColumn::Extension);
        }
        self.rebuild_flat_files();
    }

    fn apply_search_sort_click(&mut self, col: FlatSortColumn) {
        if self.flat_view_state.search_sort_col == col {
            self.flat_view_state.search_sort_desc = !self.flat_view_state.search_sort_desc;
        } else {
            self.flat_view_state.search_sort_col = col;
            self.flat_view_state.search_sort_desc =
                !matches!(col, FlatSortColumn::Name | FlatSortColumn::Extension);
        }
        if let (Some(arena_arc), Some(outcome)) =
            (self.arena.as_ref(), self.search_worker.outcome_mut())
        {
            let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
            sort_flat_node_list(
                &guard,
                &mut outcome.matches,
                self.flat_view_state.search_sort_col,
                self.flat_view_state.search_sort_desc,
            );
        }
    }

    fn dispatch_search(&mut self, ctx: &egui::Context, immediate: bool) {
        let Some(filter) = self.search_state.build_filter(self.size_metric) else {
            // Invalid size/date filter input: stop any in-flight search until fixed.
            self.search_worker.abort_in_flight();
            return;
        };

        if !filter.is_active() {
            self.clear_active_search();
            return;
        }

        if let Some(arena_arc) = self.arena.as_ref() {
            self.search_worker
                .schedule(Arc::clone(arena_arc), filter, immediate, ctx);
        }
    }

    fn clear_active_search(&mut self) {
        self.search_worker.clear();
        if let Some(arena_arc) = self.arena.as_ref() {
            let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
            self.tree_model.clear_filter(&guard);
        }
    }

    fn poll_search_worker(&mut self, ctx: &egui::Context) {
        if !self.search_worker.poll(ctx) {
            return;
        }
        let Some(arena_arc) = self.arena.as_ref() else {
            return;
        };
        let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
        let default_sort_col: FlatSortColumn = self.size_metric.into();
        let need_custom_sort = self.flat_view_state.search_sort_col != default_sort_col
            || !self.flat_view_state.search_sort_desc;

        if let Some(outcome) = self.search_worker.outcome_mut() {
            if need_custom_sort {
                sort_flat_node_list(
                    &guard,
                    &mut outcome.matches,
                    self.flat_view_state.search_sort_col,
                    self.flat_view_state.search_sort_desc,
                );
            }
            let mask = outcome.tree_mask.clone();
            let count = outcome.summary.matched_count;
            self.tree_model.apply_external_filter_mask(mask, count, &guard);
        } else if self.search_worker.error().is_some() {
            self.tree_model.clear_filter(&guard);
        }
    }

    fn trigger_relaunch_elevated(&mut self, ctx: &egui::Context) -> bool {
        let target = if self.target_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.target_path.trim()))
        };
        match relaunch_elevated(target.as_deref()) {
            Ok(()) => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                true
            }
            Err(msg) => {
                self.elevation_error = Some(msg);
                false
            }
        }
    }

    /// Returns `true` when `arena.children(dir)` is currently sorted descending by `self.size_metric`,
    /// enabling the Treemap engine's zero-sort fast path.
    fn is_children_presorted_for_treemap(&self) -> bool {
        let expected_col: SortColumn = self.size_metric.into();
        self.tree_model.sort_descending() && self.tree_model.sort_column() == expected_col
    }

    fn busy_modifying(&self) -> bool {
        self.active_scan.is_some()
            || self.active_delete_job.is_some()
            || self.active_subtree_rescan.is_some()
    }

    fn modal_open(&self) -> bool {
        self.pending_delete_confirm.is_some() || self.active_delete_job.is_some()
    }

    fn poll_update_checker(&mut self) {
        let Some(manual) = self.update_checker.poll() else {
            return;
        };
        if !manual {
            return;
        }
        // A user-initiated check always reports back, and re-shows the banner even for a
        // version that was skipped or dismissed earlier.
        match self.update_checker.state().clone() {
            UpdateCheckState::Available(release) => {
                self.update_banner_dismissed = false;
                if self.skipped_update_version.as_deref() == Some(release.version.as_str()) {
                    self.skipped_update_version = None;
                    self.persist_settings();
                }
                self.set_status_notice(
                    format!("{} Yeni sürüm mevcut: v{}", icons::INFO, release.version),
                    false,
                );
            }
            UpdateCheckState::UpToDate { .. } => {
                self.set_status_notice(
                    format!(
                        "{} dmap güncel (v{}).",
                        icons::CHECK,
                        dmap_core::update::CURRENT_VERSION
                    ),
                    false,
                );
            }
            UpdateCheckState::Failed(err) => {
                self.set_status_notice(
                    format!("{} Güncelleme denetimi başarısız: {err}", icons::WARNING),
                    true,
                );
            }
            UpdateCheckState::Idle | UpdateCheckState::Checking => {}
        }
    }

    fn start_update_download(&mut self) {
        if let UpdateCheckState::Available(release) = self.update_checker.state() {
            let release = release.clone();
            self.update_installer.start_download(&release);
        }
    }

    /// Starts the downloaded installer and closes the window. Returns `true` when closing.
    fn install_downloaded_update(&mut self, ctx: &egui::Context) -> bool {
        if self.active_delete_job.is_some() {
            return false;
        }
        let UpdateCheckState::Available(release) = self.update_checker.state() else {
            return false;
        };
        let InstallState::Ready(installer) = self.update_installer.state_for(release) else {
            return false;
        };
        match self.update_installer.launch_installer(&installer) {
            Ok(()) => {
                self.persist_settings();
                ctx.send_viewport_cmd(ViewportCommand::Close);
                true
            }
            Err(msg) => {
                self.set_status_notice(format!("{} {msg}", icons::WARNING), true);
                false
            }
        }
    }

    fn set_status_notice(&mut self, text: impl Into<String>, is_error: bool) {
        self.status_notice = Some(StatusNotice {
            text: text.into(),
            is_error,
            expires_at: Instant::now() + Duration::from_secs(if is_error { 7 } else { 5 }),
        });
    }

    fn active_status_notice(&mut self) -> Option<(&str, bool)> {
        if let Some(n) = self.status_notice.as_ref()
            && Instant::now() >= n.expires_at
        {
            self.status_notice = None;
        }
        self.status_notice
            .as_ref()
            .map(|n| (n.text.as_str(), n.is_error))
    }

    fn handle_file_command(&mut self, cmd: FileCommand, ctx: &egui::Context) {
        let Some(arena_arc) = self.arena.clone() else {
            return;
        };

        match cmd {
            FileCommand::RevealInExplorer(node_id) => {
                let path = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    if node_id.index() >= guard.len() || guard[node_id].is_virtual() {
                        return;
                    }
                    guard.full_path(node_id)
                };
                if let Err(err) = reveal_in_explorer(&path) {
                    self.set_status_notice(format!("{} {err}", icons::WARNING), true);
                }
            }
            FileCommand::CopyPaths(ids) => {
                let paths: Vec<String> = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    ids.into_iter()
                        .filter(|id| id.is_some() && id.index() < guard.len())
                        .map(|id| guard.full_path_string(id))
                        .collect()
                };
                if !paths.is_empty() {
                    copy_paths_to_clipboard(ctx, &paths);
                    let msg = if paths.len() == 1 {
                        format!("{} Tam yol panoya kopyalandı.", icons::COPY)
                    } else {
                        format!(
                            "{} {} öğenin tam yolu panoya kopyalandı.",
                            icons::COPY,
                            format_count(paths.len() as u64)
                        )
                    };
                    self.set_status_notice(msg, false);
                }
            }
            FileCommand::OpenTerminal(node_id) => {
                let (path, is_dir) = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    if node_id.index() >= guard.len() || guard[node_id].is_virtual() {
                        return;
                    }
                    (guard.full_path(node_id), guard[node_id].is_dir())
                };
                if let Err(err) = open_terminal_in_dir(&path, is_dir) {
                    self.set_status_notice(format!("{} {err}", icons::WARNING), true);
                }
            }
            FileCommand::ShowProperties(node_id) => {
                let path = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    if node_id.index() >= guard.len() || guard[node_id].is_virtual() {
                        return;
                    }
                    guard.full_path(node_id)
                };
                if let Err(err) = show_properties_dialog(&path) {
                    self.set_status_notice(format!("{} {err}", icons::WARNING), true);
                }
            }
            FileCommand::ZoomInto(dir_id) => {
                let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                self.tree_model.zoom_into(dir_id, &guard);
            }
            FileCommand::ZoomOut => {
                let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                self.tree_model.zoom_out(&guard);
            }
            FileCommand::RescanSubtree(dir_id) => {
                if self.busy_modifying() {
                    return;
                }
                let target_path = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    if dir_id.is_none()
                        || dir_id.index() >= guard.len()
                        || !guard[dir_id].is_dir()
                        || guard[dir_id].is_virtual()
                    {
                        return;
                    }
                    guard.full_path(dir_id)
                };
                info!(target = %target_path.display(), "Starting incremental subtree rescan");
                self.active_subtree_rescan = Some(ActiveSubtreeRescan::start(
                    dir_id,
                    target_path,
                    self.size_metric,
                    ctx.clone(),
                ));
            }
            FileCommand::RequestDelete { targets, mode } => {
                if self.busy_modifying() || targets.is_empty() {
                    return;
                }
                let plan = {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    DeleteBatchPlan::build(&guard, &targets, mode)
                };
                if !plan.deletable.is_empty() || !plan.blocked.is_empty() {
                    self.pending_delete_confirm = Some(PendingDeleteConfirm::new(plan));
                }
            }
        }
    }

    fn poll_delete_job(&mut self, ctx: &egui::Context) {
        let Some(job) = self.active_delete_job.as_mut() else {
            return;
        };
        let DeletePoll::Finished(report) = job.poll() else {
            return;
        };
        self.active_delete_job = None;

        let succeeded_count = report.succeeded_nodes.len();
        let failed_count = report.failed.len();

        let delta = if succeeded_count > 0 {
            self.apply_incremental_delete(&report.succeeded_nodes, ctx)
        } else {
            SubtreeDelta::default()
        };

        let freed_bytes = match self.size_metric {
            SizeMetric::Allocated => delta.delta_allocated.unsigned_abs(),
            SizeMetric::Logical => delta.delta_logical.unsigned_abs(),
        };

        if succeeded_count > 0 && failed_count == 0 {
            let verb = if report.mode == DeleteMode::Permanent {
                "kalıcı olarak silindi"
            } else {
                "Geri Dönüşüm Kutusu'na taşındı"
            };
            self.set_status_notice(
                format!(
                    "{} {} öğe {} (-{}, {})",
                    icons::TRASH,
                    format_count(succeeded_count as u64),
                    verb,
                    format_bytes(freed_bytes),
                    format_duration(report.elapsed),
                ),
                false,
            );
        } else if failed_count > 0 {
            self.set_status_notice(
                format!(
                    "{} Silme tamamlandı: {} başarılı, {} başarısız.",
                    icons::WARNING,
                    format_count(succeeded_count as u64),
                    format_count(failed_count as u64),
                ),
                true,
            );
            self.delete_report = Some(report);
            self.delete_report_open = true;
        }
    }

    fn apply_incremental_delete(&mut self, deleted_ids: &[NodeId], ctx: &egui::Context) -> SubtreeDelta {
        let Some(arena_arc) = self.arena.clone() else {
            return SubtreeDelta::default();
        };

        self.treemap_cache.abort_in_flight();
        self.search_worker.abort_in_flight();

        let sort_col = self.tree_model.sort_column();
        let sort_desc = self.tree_model.sort_descending();

        let delta = {
            let mut guard = arena_arc.write().unwrap_or_else(|e| e.into_inner());
            let d = guard.mark_deleted_and_propagate(deleted_ids, sort_col, sort_desc);
            self.refresh_derived_views_after_arena_mutation(&mut guard);
            d
        };

        if self.search_state.is_any_active() {
            self.dispatch_search(ctx, true);
        }

        delta
    }

    fn poll_subtree_rescan(&mut self, ctx: &egui::Context) {
        let Some(job) = self.active_subtree_rescan.as_mut() else {
            return;
        };
        let SubtreeRescanPoll::Finished(boxed) = job.poll() else {
            return;
        };
        self.active_subtree_rescan = None;

        let crate::file_ops::SubtreeRescanOutcome {
            target_dir,
            target_path,
            result,
            elapsed,
        } = *boxed;

        match result {
            Ok(fresh_scan) => {
                let Some(arena_arc) = self.arena.clone() else {
                    drop_in_background(fresh_scan);
                    return;
                };

                self.treemap_cache.abort_in_flight();
                self.search_worker.abort_in_flight();

                let sort_col = self.tree_model.sort_column();
                let sort_desc = self.tree_model.sort_descending();

                let splice_res = {
                    let mut guard = arena_arc.write().unwrap_or_else(|e| e.into_inner());
                    let res = guard.splice_rescanned_subtree(
                        target_dir,
                        &fresh_scan.arena,
                        sort_col,
                        sort_desc,
                    );
                    if res.is_ok() {
                        self.refresh_derived_views_after_arena_mutation(&mut guard);
                    }
                    res
                };
                drop_in_background(fresh_scan);

                match splice_res {
                    Ok(delta) => {
                        if self.search_state.is_any_active() {
                            self.dispatch_search(ctx, true);
                        }
                        let metric_delta = match self.size_metric {
                            SizeMetric::Allocated => delta.delta_allocated,
                            SizeMetric::Logical => delta.delta_logical,
                        };
                        let delta_str = format_signed_bytes(metric_delta);
                        let name = target_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| target_path.to_string_lossy().into_owned());
                        self.set_status_notice(
                            format!(
                                "{} Klasör yenilendi: {name} ({delta_str}, {})",
                                icons::REFRESH,
                                format_duration(elapsed),
                            ),
                            false,
                        );
                    }
                    Err(err) => {
                        self.set_status_notice(
                            format!("{} Alt ağaç birleştirilemedi: {err}", icons::WARNING),
                            true,
                        );
                    }
                }
            }
            Err(DmapError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                // Folder was removed externally before rescan: tombstone & propagate cleanly.
                let delta = self.apply_incremental_delete(&[target_dir], ctx);
                let freed = delta.delta_allocated.unsigned_abs();
                self.set_status_notice(
                    format!(
                        "{} Klasör diskte artık yok, ağaçtan kaldırıldı (-{}).",
                        icons::REFRESH,
                        format_bytes(freed),
                    ),
                    false,
                );
            }
            Err(DmapError::ScanCancelled) => {}
            Err(err) => {
                self.set_status_notice(
                    format!("{} Klasör yeniden taranamadı: {err}", icons::WARNING),
                    true,
                );
            }
        }
    }

    /// Synchronizes summary totals, extension breakdown, volume space nodes, virtualized tree rows,
    /// flat top-files index, and Treemap revision after an in-place `TreeArena` write.
    fn refresh_derived_views_after_arena_mutation(&mut self, guard: &mut TreeArena) {
        if let Some(summary) = self.scan_summary.as_mut() {
            if guard.root().is_some() && guard.root().index() < guard.len() {
                let root_node = guard[guard.root()];
                summary.total_logical_bytes = root_node.logical_size;
                summary.total_allocated_bytes = root_node.allocated_size;
                summary.total_files = u64::from(root_node.file_count);
                summary.total_dirs = u64::from(root_node.dir_count);
            }
            summary.ext_stats = guard.recompute_ext_stats(self.size_metric);
            if summary.volume.is_some()
                && let Ok(Some(fresh_vol)) = volume_for_path(&summary.target)
            {
                summary.volume = Some(fresh_vol);
            }
        }

        if (self.show_free_space || self.show_unknown_space)
            && self.can_show_space_nodes()
            && let Some(vol) = self.scan_summary.as_ref().and_then(|s| s.volume.clone())
        {
            let _ = guard.sync_volume_space_nodes(
                &vol,
                self.show_free_space,
                self.show_unknown_space,
                self.tree_model.sort_column(),
                self.tree_model.sort_descending(),
            );
        }

        self.tree_model.prune_deleted_and_refresh(guard);

        let ext_filter = if self.flat_view_state.filter_by_selected_ext {
            self.selected_ext
        } else {
            None
        };
        self.top_files = compute_flat_files(
            guard,
            self.flat_view_state.scope.limit(),
            self.flat_view_state.sort_col,
            self.flat_view_state.sort_desc,
            ext_filter,
        );

        self.hovered_treemap_node = None;
        self.treemap_context_node = None;
        self.scan_revision = self.scan_revision.wrapping_add(1);
    }
}

fn format_signed_bytes(delta: i64) -> String {
    if delta == 0 {
        "değişiklik yok".to_string()
    } else if delta > 0 {
        format!("+{}", format_bytes(delta as u64))
    } else {
        format!("-{}", format_bytes(delta.unsigned_abs()))
    }
}

impl eframe::App for DmapApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let want_dark = self.theme_mode.resolve_is_dark(&ctx);
        if !self.theme_applied || want_dark != self.resolved_dark {
            self.resolved_dark = want_dark;
            let palette = ThemePalette::for_dark(self.resolved_dark);
            ctx.set_visuals(palette.apply_visuals(self.resolved_dark));
            self.theme_applied = true;
        }

        if self.pending_autostart {
            self.pending_autostart = false;
            self.start_scan(&ctx);
        }

        // Global Ctrl+F shortcut focuses the search input; Ctrl+, toggles Settings.
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            self.search_state.request_focus = true;
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::Comma)) {
            self.settings_modal.open = !self.settings_modal.open;
        }

        self.poll_active_scan(&ctx);
        self.poll_delete_job(&ctx);
        self.poll_subtree_rescan(&ctx);
        self.poll_search_worker(&ctx);
        self.treemap_cache.poll(&ctx);
        self.poll_update_checker();

        let palette = ThemePalette::for_dark(self.resolved_dark);
        let is_scanning = self.active_scan.is_some();
        let busy_modifying = self.busy_modifying();
        let modal_open = self.modal_open();
        let is_cancelling = self.active_scan.as_ref().is_some_and(|s| s.cancelling);
        let can_space = self.can_show_space_nodes();
        // 1. Top Toolbar
        let (mut actions, mut any_text_focused) = show_toolbar(
            ui,
            palette,
            self.theme_mode,
            &self.volumes,
            &self.target_path,
            is_scanning,
            is_cancelling,
            self.is_elevated,
            self.size_metric,
            &mut self.search_state,
            self.arena.is_some(),
            can_space,
            &mut self.show_free_space,
            &mut self.show_unknown_space,
        );

        // 1b. Collapsible Advanced Search Filter Bar
        any_text_focused |=
            show_search_filter_bar(ui, palette, &mut self.search_state, &mut actions);
        any_text_focused |= ctx.egui_wants_keyboard_input();

        // Global F5 shortcut to scan/refresh
        if !any_text_focused && !modal_open && !busy_modifying && ctx.input(|i| i.key_pressed(Key::F5)) {
            actions.start_scan = true;
        }

        // Global Stage 6 file-operation shortcuts when no text box or modal holds focus.
        let mut pending_file_cmd: Option<FileCommand> = None;
        if !any_text_focused && !modal_open && self.arena.is_some() {
            let selected_nodes = self.tree_model.selected_nodes();
            let primary = self.tree_model.selected();
            if !selected_nodes.is_empty() {
                // egui-winit turns Ctrl+C into `Event::Copy` and, on Windows, Shift+Del into
                // `Event::Cut` instead of key events, so those shortcuts are read from the events.
                let (del_pressed, shift_held, cmd_c, alt_enter, cmd_r) = ctx.input(|i| {
                    let shift_del = i.modifiers.shift
                        && !i.modifiers.command
                        && i.events.iter().any(|e| matches!(e, egui::Event::Cut));
                    let copy = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
                    (
                        i.key_pressed(Key::Delete) || shift_del,
                        i.modifiers.shift,
                        copy || (i.modifiers.command && i.key_pressed(Key::C)),
                        i.modifiers.alt && i.key_pressed(Key::Enter),
                        i.modifiers.command && i.key_pressed(Key::R),
                    )
                });
                if del_pressed && !busy_modifying {
                    pending_file_cmd = Some(FileCommand::RequestDelete {
                        targets: selected_nodes,
                        mode: if shift_held {
                            DeleteMode::Permanent
                        } else {
                            DeleteMode::RecycleBin
                        },
                    });
                } else if cmd_c {
                    pending_file_cmd = Some(FileCommand::CopyPaths(selected_nodes));
                } else if alt_enter
                    && let Some(p) = primary
                {
                    pending_file_cmd = Some(FileCommand::ShowProperties(p));
                } else if cmd_r
                    && !busy_modifying
                    && let Some(p) = primary
                    && let Some(arena_arc) = self.arena.as_ref()
                {
                    let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                    if p.index() < guard.len() && !guard[p].is_virtual() {
                        let target_dir = if guard[p].is_dir() {
                            Some(p)
                        } else if guard[p].parent.is_some() && !guard[guard[p].parent].is_virtual() {
                            Some(guard[p].parent)
                        } else {
                            None
                        };
                        if let Some(dir_id) = target_dir {
                            pending_file_cmd = Some(FileCommand::RescanSubtree(dir_id));
                        }
                    }
                }
            }
        }

        // 2. Conditional UAC Elevation Banner
        let target_vol = find_volume_for_target(&self.target_path, &self.volumes).cloned();
        show_uac_banner(
            ui,
            palette,
            target_vol.as_ref(),
            self.is_elevated,
            self.uac_banner_dismissed,
            self.elevation_error.as_deref(),
            &mut actions,
        );

        // 2b. "New version available" banner
        if !self.update_banner_dismissed
            && let UpdateCheckState::Available(release) = self.update_checker.state()
            && self.skipped_update_version.as_deref() != Some(release.version.as_str())
        {
            let install = self.update_installer.state_for(release);
            let can_self_update = UpdateInstaller::can_self_update(release);
            let busy = self.active_delete_job.is_some();
            show_update_banner(
                ui,
                palette,
                release,
                &install,
                can_self_update,
                busy,
                &mut actions,
            );
        }

        // Process toolbar, filter bar, and UAC actions
        if let Some(idx) = actions.selected_volume_idx
            && let Some(vol) = self.volumes.get(idx)
        {
            self.target_path = vol.mount_point.to_string_lossy().into_owned();
            self.uac_banner_dismissed = false;
            self.elevation_error = None;
        }
        if actions.refresh_volumes
            && let Ok(vols) = discover_volumes()
        {
            let count = vols.len();
            self.volumes = vols;
            self.set_status_notice(
                format!("{} Sürücü listesi yenilendi ({count} sürücü).", icons::REFRESH),
                false,
            );
        }
        if actions.pick_folder
            && let Some(folder) = rfd::FileDialog::new().pick_folder()
        {
            self.target_path = folder.to_string_lossy().into_owned();
            self.uac_banner_dismissed = false;
            self.elevation_error = None;
        }
        if actions.toggle_theme {
            self.theme_mode = self.theme_mode.next();
            self.theme_applied = false;
            self.persist_settings();
        }
        if let Some(metric) = actions.size_metric_changed {
            self.apply_size_metric_change(metric, &ctx);
            self.persist_settings();
        }
        if actions.space_nodes_toggled {
            self.sync_space_nodes_on_arena();
            if self.search_state.is_any_active() {
                self.dispatch_search(&ctx, true);
            }
            self.persist_settings();
        }
        if actions.export_csv {
            self.export_current_csv();
        }
        if actions.export_json {
            self.export_current_json();
        }
        if actions.save_snapshot {
            self.save_current_snapshot();
        }
        if actions.open_snapshot {
            self.open_snapshot_dialog();
        }
        if actions.open_diff {
            self.diff_modal.open = true;
        }
        if actions.open_settings {
            self.settings_modal.open = true;
        }
        if actions.clear_search {
            self.clear_active_search();
        } else if actions.search_changed_immediate {
            if self.search_state.is_any_active() && self.active_tab == MainTab::TopFiles {
                self.active_tab = MainTab::SearchResults;
            }
            self.dispatch_search(&ctx, true);
        } else if actions.search_changed_debounced {
            self.dispatch_search(&ctx, false);
        }
        if let Some(url) = actions.open_update_page.take() {
            ctx.open_url(egui::OpenUrl::new_tab(url));
        }
        if actions.start_update_download {
            self.start_update_download();
        }
        if actions.install_update && self.install_downloaded_update(&ctx) {
            return;
        }
        if actions.dismiss_update_banner {
            self.update_banner_dismissed = true;
        }
        if let Some(version) = actions.skip_update_version.take() {
            self.skipped_update_version = Some(version);
            self.persist_settings();
        }
        if actions.dismiss_uac_banner {
            self.uac_banner_dismissed = true;
            self.elevation_error = None;
        }
        if actions.relaunch_elevated && self.trigger_relaunch_elevated(&ctx) {
            return;
        }
        if actions.stop_scan
            && let Some(scan) = self.active_scan.as_mut()
        {
            scan.request_cancel();
        }
        if actions.start_scan && !is_scanning {
            self.start_scan(&ctx);
        }

        // Hold a single shared read lock over `TreeArena` across all panes in this frame
        // (concurrent with both Cushion Treemap and Search background workers!).
        let mut main_actions = crate::ui::tree_table::MainPaneActions::default();
        let mut pending_reveal: Option<NodeId> = None;
        let mut pending_zoom_into: Option<NodeId> = None;
        let mut pending_zoom_out = false;
        let mut pending_clear_ext = false;
        let mut pending_filter_ext_in_search: Option<ExtId> = None;
        let mut pending_open_error_report = false;
        let prev_selected_ext = self.selected_ext;

        let active_notice = self
            .active_status_notice()
            .map(|(text, is_err)| (text.to_string(), is_err));
        let subtree_rescan_target = self
            .active_subtree_rescan
            .as_ref()
            .map(|r| r.target_path.clone());

        let children_presorted = self.is_children_presorted_for_treemap();
        let search_active = self.search_state.is_any_active();
        let search_busy = self.search_worker.is_busy();
        let effective_search_error = self
            .search_state
            .parse_error
            .as_deref()
            .or_else(|| self.search_worker.error());

        {
            let arena_guard = self
                .arena
                .as_ref()
                .map(|a| a.read().unwrap_or_else(|e| e.into_inner()));
            let arena_ref = arena_guard.as_deref();

            // 3. Bottom Status Bar (anchored below all panes; clickable Access Denied pill)
            let status_actions = show_status_bar(
                ui,
                palette,
                self.active_scan.as_ref().map(|s| s.target.as_path()),
                self.active_scan
                    .as_ref()
                    .and_then(|s| s.latest_progress.as_ref()),
                subtree_rescan_target.as_deref(),
                active_notice
                    .as_ref()
                    .map(|(s, is_err)| (s.as_str(), *is_err)),
                arena_ref,
                self.scan_summary.as_ref(),
                self.tree_model.selected(),
                self.hovered_treemap_node,
                self.size_metric,
                self.last_error.as_deref(),
            );
            pending_open_error_report |= status_actions.open_error_report;

            // 4. Bottom Resizable Cushion Treemap Pane
            egui::Panel::bottom("dmap_treemap_pane")
                .resizable(true)
                .default_size(250.0)
                .min_size(110.0)
                .max_size(560.0)
                .frame(
                    egui::Frame::NONE
                        .fill(palette.bg_canvas)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle)),
                )
                .show(ui, |ui| {
                    let tm_actions = show_treemap_pane(
                        ui,
                        palette,
                        self.arena.as_ref(),
                        arena_ref,
                        self.scan_revision,
                        &self.tree_model,
                        self.size_metric,
                        children_presorted,
                        self.selected_ext,
                        self.palette_preset,
                        &mut self.cushion_params,
                        &mut self.treemap_settings_open,
                        &mut self.treemap_context_node,
                        busy_modifying,
                        &mut self.treemap_cache,
                    );
                    if self.hovered_treemap_node != tm_actions.hovered_node {
                        self.hovered_treemap_node = tm_actions.hovered_node;
                        ctx.request_repaint();
                    }
                    pending_reveal = tm_actions.reveal_node;
                    pending_zoom_into = tm_actions.zoom_into;
                    pending_zoom_out = tm_actions.zoom_out;
                    pending_clear_ext = tm_actions.clear_ext_filter;
                    if tm_actions.file_command.is_some() {
                        pending_file_cmd = tm_actions.file_command;
                    }
                });

            // 5. Top-Right Resizable Extension Breakdown Pane
            egui::Panel::right("dmap_ext_panel")
                .resizable(true)
                .default_size(350.0)
                .min_size(250.0)
                .max_size(560.0)
                .frame(
                    egui::Frame::NONE
                        .fill(palette.bg_surface)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle)),
                )
                .show(ui, |ui| {
                    let ext_slice = self
                        .scan_summary
                        .as_ref()
                        .map(|s| s.ext_stats.as_slice())
                        .unwrap_or(&[]);
                    let ext_actions = show_ext_panel(
                        ui,
                        palette,
                        arena_ref,
                        ext_slice,
                        self.size_metric,
                        &mut self.selected_ext,
                        &mut self.ext_panel_state,
                    );
                    pending_filter_ext_in_search = ext_actions.filter_in_search;
                });

            // 6. Top-Left Central Pane: Directory Tree, Flat Top Files & Search Results
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(palette.bg_surface)
                        .inner_margin(Margin::ZERO),
                )
                .show(ui, |ui| {
                    main_actions = show_main_pane(
                        ui,
                        palette,
                        &mut self.active_tab,
                        arena_ref,
                        &mut self.tree_model,
                        &mut self.tree_scroll,
                        &self.top_files,
                        &self.flat_view_state,
                        self.selected_ext,
                        self.size_metric,
                        search_active,
                        search_busy,
                        self.search_worker.outcome(),
                        effective_search_error,
                        any_text_focused || modal_open,
                        self.active_scan.as_ref().map(|s| s.target.as_path()),
                        self.active_scan
                            .as_ref()
                            .and_then(|s| s.latest_progress.as_ref()),
                        busy_modifying,
                    );
                });

            // Apply Treemap -> TreeView bidirectional navigation while holding read lock.
            if let Some(arena) = arena_ref {
                if let Some(node_id) = pending_reveal {
                    self.tree_model.reveal_node(node_id, arena);
                    self.active_tab = MainTab::DirectoryTree;
                }
                if let Some(dir_id) = pending_zoom_into {
                    self.tree_model.zoom_into(dir_id, arena);
                } else if pending_zoom_out {
                    self.tree_model.zoom_out(arena);
                }
            }
        } // <-- read guard dropped cleanly before any write lock or search dispatch

        if pending_open_error_report {
            self.error_report_open = true;
        }
        if pending_clear_ext {
            self.selected_ext = None;
        }

        // If user clicked "Dosyalar" or double-clicked an extension, open Search Results for it.
        if let Some(ext_id) = pending_filter_ext_in_search
            && let Some(arena_arc) = self.arena.as_ref()
        {
            let ext_token = {
                let guard = arena_arc.read().unwrap_or_else(|e| e.into_inner());
                match guard.extensions().resolve(ext_id) {
                    Some(s) => s.to_string(),
                    None => "[uzantısız]".to_string(),
                }
            };
            self.search_state.clear_all();
            self.search_state.extensions_text = ext_token;
            self.search_state.filters_open = true;
            self.active_tab = MainTab::SearchResults;
            self.dispatch_search(&ctx, true);
        }

        // Handle deferred MainPane mutations
        if let Some(col) = main_actions.tree_sort_clicked {
            self.apply_tree_sort_click(col);
        }
        if let Some(scope) = main_actions.flat_scope_changed {
            self.flat_view_state.scope = scope;
            self.rebuild_flat_files();
        }
        if let Some(col) = main_actions.flat_sort_clicked {
            self.apply_flat_sort_click(col);
        }
        if let Some(enabled) = main_actions.flat_ext_filter_toggled {
            self.flat_view_state.filter_by_selected_ext = enabled;
            self.rebuild_flat_files();
        } else if self.selected_ext != prev_selected_ext
            && self.flat_view_state.filter_by_selected_ext
        {
            if self.selected_ext.is_none() {
                self.flat_view_state.filter_by_selected_ext = false;
            }
            self.rebuild_flat_files();
        }
        if let Some(col) = main_actions.search_sort_clicked {
            self.apply_search_sort_click(col);
        }
        if main_actions.clear_search {
            self.search_state.clear_all();
            self.clear_active_search();
        }
        if main_actions.file_command.is_some() {
            pending_file_cmd = main_actions.file_command;
        }
        if let Some(cmd) = pending_file_cmd {
            self.handle_file_command(cmd, &ctx);
        }

        // 7. Native OS Access Denied & Scan Error Report Window
        let err_actions = show_error_report_window(
            &ctx,
            palette,
            self.scan_summary.as_ref(),
            self.is_elevated,
            &mut self.error_report_open,
            &mut self.error_report_filter,
        );
        if err_actions.relaunch_elevated && self.trigger_relaunch_elevated(&ctx) {
            return;
        }

        // 8. Stage 6 Modals: Safe Deletion Confirmation, Batch Delete Progress & Error Report
        if let Some(mut confirm) = self.pending_delete_confirm.take() {
            match show_delete_confirm_modal(&ctx, palette, &mut confirm) {
                DeleteConfirmOutcome::Pending => {
                    self.pending_delete_confirm = Some(confirm);
                }
                DeleteConfirmOutcome::Cancelled => {}
                DeleteConfirmOutcome::Confirmed => {
                    self.active_delete_job =
                        Some(ActiveDeleteJob::start(&confirm.plan, ctx.clone()));
                }
            }
        }
        if let Some(job) = self.active_delete_job.as_mut() {
            show_delete_progress_modal(&ctx, palette, job);
        }
        if let Some(report) = self.delete_report.as_ref() {
            show_delete_report_modal(&ctx, palette, report, &mut self.delete_report_open);
        }

        // 9. Stage 7 Native OS Windows: Settings Persistence & Snapshot Diff Comparison
        let (install_state, can_self_update) = match self.update_checker.state() {
            UpdateCheckState::Available(release) => (
                self.update_installer.state_for(release),
                UpdateInstaller::can_self_update(release),
            ),
            _ => (InstallState::Idle, false),
        };
        let mut settings_data = SettingsData {
            theme_mode: &mut self.theme_mode,
            size_unit: &mut self.size_unit,
            size_metric: &mut self.size_metric,
            show_free_space: &mut self.show_free_space,
            show_unknown_space: &mut self.show_unknown_space,
            palette_preset: &mut self.palette_preset,
            cushion_params: &mut self.cushion_params,
            exclude_text: &mut self.exclude_text,
            exclude_patterns: &mut self.exclude_patterns,
            check_updates_on_startup: &mut self.check_updates_on_startup,
            update_state: self.update_checker.state(),
            install_state,
            can_self_update,
        };
        let settings_actions =
            show_settings_window(&ctx, palette, &mut self.settings_modal, &mut settings_data);
        if settings_actions.check_updates_now {
            self.update_checker.start(true);
        }
        if settings_actions.start_update_download {
            self.start_update_download();
        }
        if settings_actions.install_update && self.install_downloaded_update(&ctx) {
            return;
        }
        if let Some(url) = settings_actions.open_url.clone() {
            ctx.open_url(egui::OpenUrl::new_tab(url));
        }
        if settings_actions.theme_changed {
            self.theme_applied = false;
        }
        if settings_actions.unit_changed {
            set_active_size_unit(self.size_unit);
        }
        if let Some(metric) = settings_actions.size_metric_changed {
            self.apply_size_metric_change(metric, &ctx);
        }
        if settings_actions.space_nodes_toggled {
            self.sync_space_nodes_on_arena();
            if self.search_state.is_any_active() {
                self.dispatch_search(&ctx, true);
            }
        }
        if settings_actions.palette_changed {
            set_active_palette_preset(self.palette_preset);
        }
        let current_cushion_key = self.cushion_params.cache_key();
        if settings_actions.changed || current_cushion_key != self.last_cushion_key {
            self.last_cushion_key = current_cushion_key;
            self.persist_settings();
        }

        if self.diff_modal.open {
            let live_guard = self
                .arena
                .as_ref()
                .map(|a| a.read().unwrap_or_else(|e| e.into_inner()));
            let live_label = self
                .scan_summary
                .as_ref()
                .map(|s| s.target.display().to_string());
            show_diff_window(
                &ctx,
                palette,
                &mut self.diff_modal,
                live_guard.as_deref(),
                live_label.as_deref(),
                self.size_metric,
            );
        }

        // Keep live scanning animations and progress counters silky smooth (~30 FPS).
        if self.active_scan.is_some()
            || self.active_delete_job.is_some()
            || self.active_subtree_rescan.is_some()
            || self.treemap_cache.is_rendering()
            || self.search_worker.is_busy()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}
