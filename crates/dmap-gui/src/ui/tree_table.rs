//! Top-left main panel: Virtualized Directory Tree View, Flat "En Büyük Dosyalar" View,
//! and "Arama Sonuçları" View with sortable headers, visual percentage bars, vector icons,
//! keyboard navigation, and live Treemap/Tree cross-navigation.

use std::path::Path;

use dmap_core::{
    ExtId, NodeFlags, NodeId, SearchOutcome, SizeMetric, SortColumn, TreeArena,
};
use dmap_scanner::{LiveItemStatus, ScanPhase, ScanProgress};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, Margin, Pos2, Rect, RichText, Sense,
    Stroke, Vec2,
};

use crate::colors::{ThemePalette, depth_bar_color, extension_color};
use crate::format::{format_bytes, format_count, format_duration, format_mtime, format_percentage};
use crate::icons;
use crate::tree_model::{FlatFileScope, FlatSortColumn, TreeViewModel};
use crate::ui::ext_panel::format_ext_label;
use crate::ui::file_actions_ui::{FileCommand, show_node_context_menu};

const ROW_HEIGHT: f32 = 24.0;
const HEADER_HEIGHT: f32 = 26.0;
const INDENT_STEP: f32 = 16.0;

/// Active sub-view tab in the top-left main panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MainTab {
    #[default]
    DirectoryTree,
    TopFiles,
    SearchResults,
}

/// Persistent scroll telemetry used to scroll the selected row into view cleanly.
#[derive(Debug, Clone, Copy, Default)]
pub struct TreeScrollState {
    pub last_offset_y: f32,
    pub last_viewport_h: f32,
}

/// Persistent UI configuration for the Flat "En Büyük Dosyalar" and "Arama Sonuçları" tables.
#[derive(Debug, Clone, Copy)]
pub struct FlatViewState {
    pub scope: FlatFileScope,
    pub sort_col: FlatSortColumn,
    pub sort_desc: bool,
    pub filter_by_selected_ext: bool,
    pub search_sort_col: FlatSortColumn,
    pub search_sort_desc: bool,
}

impl Default for FlatViewState {
    fn default() -> Self {
        Self {
            scope: FlatFileScope::Top1000,
            sort_col: FlatSortColumn::AllocatedSize,
            sort_desc: true,
            filter_by_selected_ext: false,
            search_sort_col: FlatSortColumn::AllocatedSize,
            search_sort_desc: true,
        }
    }
}

/// Deferred mutations emitted by [`show_main_pane`] so rendering holds only an `RwLock::read()`.
#[derive(Debug, Default)]
pub struct MainPaneActions {
    pub tree_sort_clicked: Option<SortColumn>,
    pub flat_scope_changed: Option<FlatFileScope>,
    pub flat_sort_clicked: Option<FlatSortColumn>,
    pub flat_ext_filter_toggled: Option<bool>,
    pub search_sort_clicked: Option<FlatSortColumn>,
    pub clear_search: bool,
    pub file_command: Option<FileCommand>,
}

#[allow(clippy::too_many_arguments)]
pub fn show_main_pane(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    active_tab: &mut MainTab,
    arena: Option<&TreeArena>,
    tree_model: &mut TreeViewModel,
    scroll_state: &mut TreeScrollState,
    top_files: &[NodeId],
    flat_state: &FlatViewState,
    selected_ext: Option<ExtId>,
    size_metric: SizeMetric,
    search_active: bool,
    search_busy: bool,
    search_outcome: Option<&SearchOutcome>,
    search_error: Option<&str>,
    search_focused: bool,
    scanning_target: Option<&Path>,
    scan_progress: Option<&ScanProgress>,
    busy_modifying: bool,
) -> MainPaneActions {
    let mut actions = MainPaneActions::default();
    let is_scanning = scanning_target.is_some();

    // Sub-header: Tab switcher + Search summary badge + Breadcrumb navigation
    // Matches the exact 28px header height of the right-hand Extension panel so dividers align.
    const SUB_HEADER_H: f32 = 28.0;
    egui::Frame::NONE
        .fill(palette.bg_elevated)
        .inner_margin(Margin::symmetric(8, 5))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = SUB_HEADER_H;
            ui.spacing_mut().button_padding = Vec2::new(8.0, 0.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), SUB_HEADER_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(SUB_HEADER_H);
                    ui.spacing_mut().item_spacing.x = 6.0;

                    let tree_active = *active_tab == MainTab::DirectoryTree;
                    if pane_tab_button(
                        ui,
                        palette,
                        tree_active,
                        icons::TREE,
                        "Dizin Ağacı",
                        if tree_active {
                            palette.accent
                        } else {
                            palette.text_secondary
                        },
                    ) {
                        *active_tab = MainTab::DirectoryTree;
                    }

                    let top_label = if top_files.is_empty() {
                        "En Büyük Dosyalar".to_string()
                    } else {
                        format!(
                            "En Büyük Dosyalar ({})",
                            format_count(top_files.len() as u64)
                        )
                    };
                    let top_active = *active_tab == MainTab::TopFiles;
                    if pane_tab_button(
                        ui,
                        palette,
                        top_active,
                        icons::TOP_FILES,
                        &top_label,
                        if top_active {
                            palette.accent
                        } else {
                            palette.text_secondary
                        },
                    ) {
                        *active_tab = MainTab::TopFiles;
                    }

                    let search_tab_label = if search_busy {
                        "Arama Sonuçları (...)".to_string()
                    } else if let Some(out) = search_outcome {
                        format!(
                            "Arama Sonuçları ({})",
                            format_count(out.summary.matched_count as u64)
                        )
                    } else {
                        "Arama Sonuçları".to_string()
                    };
                    let search_tab_active = *active_tab == MainTab::SearchResults;
                    let search_tab_color = if search_error.is_some() {
                        palette.danger
                    } else if search_tab_active || search_active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    };
                    if pane_tab_button(
                        ui,
                        palette,
                        search_tab_active,
                        icons::SEARCH,
                        &search_tab_label,
                        search_tab_color,
                    ) {
                        *active_tab = MainTab::SearchResults;
                    }

                    if *active_tab == MainTab::DirectoryTree && tree_model.is_filter_active() {
                        ui.separator();
                        let summary_badge = if let Some(out) = search_outcome {
                            let sz = match size_metric {
                                SizeMetric::Allocated => out.summary.total_allocated_bytes,
                                SizeMetric::Logical => out.summary.total_logical_bytes,
                            };
                            format!(
                                "Filtre: {} eşleşme ({})",
                                format_count(out.summary.matched_count as u64),
                                format_bytes(sz),
                            )
                        } else {
                            format!(
                                "Filtre: {} eşleşme",
                                format_count(tree_model.filter_match_count() as u64)
                            )
                        };
                        ui.label(
                            RichText::new(summary_badge)
                                .size(12.0)
                                .color(palette.accent),
                        );
                    }

                    let sel_count = tree_model.selection_count();
                    if sel_count > 1 {
                        ui.separator();
                        egui::Frame::NONE
                            .fill(palette.accent_soft)
                            .stroke(Stroke::new(1.0_f32, palette.accent))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{sel_count} öğe seçili"))
                                        .size(11.0)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                            });
                    }

                    // Folder navigation (Üst / breadcrumb / İçine Gir) lives in one place only:
                    // the treemap header, which is always visible and shares the same zoom root.
                },
            );
        });

    // When a scan is actively running and the user is on the Directory Tree tab, show the
    // live WinDirStat-style streaming tree immediately instead of hiding progress until finish.
    if let Some(target_path) = scanning_target
        && *active_tab == MainTab::DirectoryTree
    {
        show_live_scanning_tree(ui, palette, target_path, scan_progress, size_metric);
        return actions;
    }

    let Some(arena) = arena else {
        show_empty_state(ui, palette, is_scanning);
        return actions;
    };

    match *active_tab {
        MainTab::DirectoryTree => {
            actions.tree_sort_clicked = show_directory_tree(
                ui,
                palette,
                arena,
                tree_model,
                scroll_state,
                size_metric,
                search_focused,
                busy_modifying,
                &mut actions.file_command,
            );
        }
        MainTab::TopFiles => {
            let nav = show_top_files_table(
                ui,
                palette,
                arena,
                top_files,
                flat_state,
                selected_ext,
                tree_model,
                size_metric,
                busy_modifying,
                &mut actions,
            );
            apply_flat_navigation(nav, top_files, arena, tree_model, active_tab);
        }
        MainTab::SearchResults => {
            let matches = search_outcome.map(|o| o.matches.as_slice()).unwrap_or(&[]);
            let nav = show_search_results_table(
                ui,
                palette,
                arena,
                search_active,
                search_busy,
                search_outcome,
                search_error,
                flat_state.search_sort_col,
                flat_state.search_sort_desc,
                tree_model,
                size_metric,
                busy_modifying,
                &mut actions,
            );
            apply_flat_navigation(nav, matches, arena, tree_model, active_tab);
        }
    }

    actions
}

#[derive(Debug, Default)]
struct FlatNavigation {
    /// Highlight this node exclusively in both TreeViewModel and Treemap without leaving the current tab.
    select_and_sync: Option<NodeId>,
    /// `Ctrl+Click` toggle in multi-selection.
    toggle_select: Option<NodeId>,
    /// `Shift+Click` contiguous range selection `(row_idx, additive)`.
    range_select: Option<(usize, bool)>,
    /// Right-click selection preparation (preserves existing multi-selection if already included).
    context_select: Option<NodeId>,
    /// Reveal this node in TreeViewModel and switch directly to the Directory Tree tab.
    jump_to_tree: Option<NodeId>,
}

fn apply_flat_navigation(
    nav: FlatNavigation,
    ordered_nodes: &[NodeId],
    arena: &TreeArena,
    tree_model: &mut TreeViewModel,
    active_tab: &mut MainTab,
) {
    if let Some(node_id) = nav.jump_to_tree {
        tree_model.reveal_node(node_id, arena);
        *active_tab = MainTab::DirectoryTree;
    } else if let Some((idx, additive)) = nav.range_select {
        tree_model.select_range_in_nodes(ordered_nodes, idx, additive);
    } else if let Some(node_id) = nav.toggle_select {
        tree_model.toggle_select_node(node_id);
    } else if let Some(node_id) = nav.context_select {
        tree_model.prepare_context_menu_selection(node_id);
    } else if let Some(node_id) = nav.select_and_sync {
        tree_model.reveal_node(node_id, arena);
    }
}

fn show_live_scanning_tree(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    target_path: &Path,
    progress: Option<&ScanProgress>,
    size_metric: SizeMetric,
) {
    let time_secs = ui.input(|i| i.time);

    // 1. Live Scan Telemetry Strip (phase, deterministic/animated bar, speed, active path)
    egui::Frame::NONE
        .fill(palette.bg_canvas)
        .inner_margin(Margin::symmetric(10, 6))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.spinner();

                let (phase_label, bar_frac, animate_bar) = match progress {
                    Some(p) => {
                        let lbl = match p.phase {
                            ScanPhase::Initializing => "Hazırlanıyor...",
                            ScanPhase::ReadingMft => "NTFS $MFT Okunuyor",
                            ScanPhase::BuildingTree => "Dizin Ağacı Kuruluyor",
                            ScanPhase::WalkingFilesystem => "Dosya Sistemi Taranıyor",
                            ScanPhase::Aggregating => "Boyutlar Hesaplanıyor",
                            ScanPhase::Completed => "Tamamlandı",
                            ScanPhase::Cancelled => "İptal Ediliyor...",
                        };
                        if p.mft_records_total > 0 {
                            let f = (p.mft_records_processed as f32 / p.mft_records_total as f32)
                                .clamp(0.0, 1.0);
                            (lbl, f, false)
                        } else {
                            let f = ((time_secs as f32 * 0.45) % 1.0).clamp(0.06, 0.94);
                            (lbl, f, true)
                        }
                    }
                    None => ("Tarama başlatılıyor...", 0.15, true),
                };

                let bar = if animate_bar {
                    egui::ProgressBar::new(bar_frac)
                        .desired_width(140.0)
                        .desired_height(14.0)
                        .animate(true)
                } else {
                    egui::ProgressBar::new(bar_frac)
                        .desired_width(140.0)
                        .desired_height(14.0)
                        .text(format!("{:.0}%", bar_frac * 100.0))
                };
                ui.add(bar);

                ui.label(
                    RichText::new(phase_label)
                        .strong()
                        .size(12.0)
                        .color(palette.accent),
                );

                if let Some(p) = progress {
                    let active_bytes = match size_metric {
                        SizeMetric::Allocated => p.bytes_scanned,
                        SizeMetric::Logical => p.logical_bytes_scanned,
                    };
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  {} dosya, {} klasör",
                            format_bytes(active_bytes),
                            format_count(p.files_scanned),
                            format_count(p.dirs_scanned),
                        ))
                        .size(12.0)
                        .color(palette.text_primary),
                    );

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format_duration(p.elapsed))
                                .monospace()
                                .size(11.5)
                                .color(palette.text_secondary),
                        );
                        ui.separator();
                        ui.label(
                            RichText::new(format!("{}/sn", format_count(p.files_per_sec as u64)))
                                .monospace()
                                .size(11.5)
                                .color(palette.text_secondary),
                        );
                    });
                }
            });

            if let Some(path_str) = progress.and_then(|p| p.current_path.as_deref()) {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(path_str)
                            .monospace()
                            .size(11.0)
                            .color(palette.text_muted),
                    )
                    .truncate(),
                );
            }
        });

    // 2. Identical Column Header Row matching the completed Directory Tree
    let header_rect = ui
        .allocate_space(Vec2::new(ui.available_width(), HEADER_HEIGHT))
        .1;
    {
        let painter = ui.painter();
        painter.rect_filled(header_rect, 0.0, palette.bg_canvas);
        painter.line_segment(
            [header_rect.left_bottom(), header_rect.right_bottom()],
            Stroke::new(1.0_f32, palette.border_subtle),
        );

        let cols = TreeColumns::compute(header_rect);
        let headers = [
            (cols.name, "Ad", Align2::LEFT_CENTER),
            (cols.bar, "İlerleme / Kullanım", Align2::LEFT_CENTER),
            (cols.pct, "%", Align2::RIGHT_CENTER),
            (cols.allocated, "Diskteki", Align2::RIGHT_CENTER),
            (cols.logical, "Mantıksal", Align2::RIGHT_CENTER),
            (cols.items, "Öğeler", Align2::RIGHT_CENTER),
            (cols.mtime, "Son Değiştirilme", Align2::RIGHT_CENTER),
        ];
        for (idx, (rect, label, align)) in headers.into_iter().enumerate() {
            let pos = match align {
                Align2::LEFT_CENTER => Pos2::new(rect.left() + 8.0, rect.center().y),
                _ => Pos2::new(rect.right() - 8.0, rect.center().y),
            };
            painter.text(
                pos,
                align,
                label,
                FontId::proportional(11.5),
                palette.text_secondary,
            );
            if idx > 0 {
                painter.line_segment(
                    [
                        Pos2::new(rect.left(), rect.top() + 5.0),
                        Pos2::new(rect.left(), rect.bottom() - 5.0),
                    ],
                    Stroke::new(1.0_f32, palette.border_subtle),
                );
            }
        }
    }

    let entries = progress.map(|p| p.live_entries.as_slice()).unwrap_or(&[]);
    let total_rows = 1 + entries.len();
    let root_alloc = progress.map_or(0, |p| p.bytes_scanned);
    let root_logical = progress.map_or(0, |p| p.logical_bytes_scanned);
    let root_total_metric = match size_metric {
        SizeMetric::Allocated => root_alloc,
        SizeMetric::Logical => root_logical,
    };
    let root_items = progress.map_or(0, |p| p.files_scanned.saturating_add(p.dirs_scanned));
    let root_label = target_path.to_string_lossy();
    let is_mft_mode = progress.is_some_and(|p| p.mft_records_total > 0);
    let mft_pct = progress.and_then(|p| {
        if p.mft_records_total > 0 {
            Some((p.mft_records_processed as f64 / p.mft_records_total as f64 * 100.0).clamp(0.0, 100.0))
        } else {
            None
        }
    });

    // 3. Virtualized Live Tree Rows (Root + live top-level children)
    egui::ScrollArea::vertical()
        .id_salt("dmap_live_scan_tree_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, total_rows, |ui, row_range| {
            ui.spacing_mut().item_spacing.y = 0.0;

            for row_idx in row_range {
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::hover(),
                );
                let bg = if resp.hovered() {
                    palette.row_hover
                } else if row_idx % 2 == 1 {
                    palette.row_alt
                } else {
                    palette.bg_surface
                };
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, bg);

                let cols = TreeColumns::compute(rect);
                let cy = rect.center().y;

                if row_idx == 0 {
                    // Root row
                    let indent_x = cols.name.left() + 8.0;
                    let arrow_center = Pos2::new(indent_x + 7.0, cy);
                    if !entries.is_empty() {
                        draw_disclosure_arrow(&painter, arrow_center, true, palette.text_secondary);
                    }
                    let icon_center = Pos2::new(indent_x + 24.0, cy);
                    draw_folder_icon(&painter, icon_center, palette.folder_icon, true);

                    let name_left = indent_x + 35.0;
                    let name_clip = Rect::from_min_max(
                        Pos2::new(name_left, rect.top()),
                        Pos2::new(cols.name.right() - 6.0, rect.bottom()),
                    );
                    painter.with_clip_rect(name_clip).text(
                        Pos2::new(name_left, cy),
                        Align2::LEFT_CENTER,
                        root_label.as_ref(),
                        FontId::proportional(12.5),
                        palette.text_primary,
                    );

                    // Root animated Pac-Man / MFT progress bar in Kullanım column
                    let bar_rect = Rect::from_min_max(
                        Pos2::new(cols.bar.left() + 8.0, cy - 5.0),
                        Pos2::new(cols.bar.right() - 8.0, cy + 5.0),
                    );
                    if bar_rect.width() > 8.0 {
                        painter.rect_filled(bar_rect, CornerRadius::same(3), palette.bar_track);
                        if let Some(pct) = mft_pct {
                            let fill_w = (bar_rect.width() * (pct as f32 / 100.0)).max(2.0);
                            let fill = Rect::from_min_size(
                                bar_rect.min,
                                Vec2::new(fill_w, bar_rect.height()),
                            );
                            painter.rect_filled(fill, CornerRadius::same(3), palette.accent);
                        } else {
                            draw_pacman_progress(&painter, bar_rect, time_secs, 0, bg, palette.folder_icon);
                        }
                    }

                    let pct_text = if let Some(pct) = mft_pct {
                        format_percentage(pct)
                    } else if root_total_metric > 0 {
                        "100.0%".to_string()
                    } else {
                        "—".to_string()
                    };
                    painter.text(
                        Pos2::new(cols.pct.right() - 8.0, cy),
                        Align2::RIGHT_CENTER,
                        pct_text,
                        FontId::monospace(11.0),
                        palette.accent,
                    );
                    painter.text(
                        Pos2::new(cols.allocated.right() - 8.0, cy),
                        Align2::RIGHT_CENTER,
                        format_bytes(root_alloc),
                        FontId::monospace(11.5),
                        palette.text_primary,
                    );
                    painter.text(
                        Pos2::new(cols.logical.right() - 8.0, cy),
                        Align2::RIGHT_CENTER,
                        format_bytes(root_logical),
                        FontId::monospace(11.5),
                        palette.text_secondary,
                    );
                    painter.text(
                        Pos2::new(cols.items.right() - 8.0, cy),
                        Align2::RIGHT_CENTER,
                        format_count(root_items),
                        FontId::monospace(11.0),
                        palette.text_secondary,
                    );
                    continue;
                }

                // Child entry row
                let entry = &entries[row_idx - 1];
                let guide_x = cols.name.left() + 15.0;
                painter.line_segment(
                    [Pos2::new(guide_x, rect.top()), Pos2::new(guide_x, rect.bottom())],
                    Stroke::new(1.0_f32, palette.border_subtle.linear_multiply(0.55)),
                );

                let indent_x = cols.name.left() + 8.0 + INDENT_STEP;
                let icon_center = Pos2::new(indent_x + 24.0, cy);
                if icon_center.x + 8.0 < cols.name.right() {
                    if entry.is_dir {
                        let expanded = entry.status == LiveItemStatus::Scanning;
                        draw_folder_icon(&painter, icon_center, palette.folder_icon, expanded);
                    } else {
                        let ext = entry
                            .name
                            .rsplit_once('.')
                            .map(|(_, e)| e.to_ascii_lowercase());
                        let ext_col = extension_color(ext.as_deref());
                        draw_file_icon(&painter, icon_center, palette.file_icon, ext_col);
                    }
                }

                let name_left = indent_x + 35.0;
                if name_left < cols.name.right() - 4.0 {
                    let name_clip = Rect::from_min_max(
                        Pos2::new(name_left, rect.top()),
                        Pos2::new(cols.name.right() - 6.0, rect.bottom()),
                    );
                    let (disp_name, name_col) = if entry.status == LiveItemStatus::AccessDenied {
                        (format!("{}  [Erişim Yok]", entry.name), palette.warning_text)
                    } else if entry.status == LiveItemStatus::Queued {
                        (entry.name.clone(), palette.text_secondary)
                    } else {
                        (entry.name.clone(), palette.text_primary)
                    };
                    painter.with_clip_rect(name_clip).text(
                        Pos2::new(name_left, cy),
                        Align2::LEFT_CENTER,
                        disp_name,
                        FontId::proportional(12.0),
                        name_col,
                    );
                }

                // Live progress / usage bar in Kullanım column
                let entry_metric = match size_metric {
                    SizeMetric::Allocated => entry.allocated_size,
                    SizeMetric::Logical => entry.logical_size,
                };
                let ratio = if root_total_metric > 0 {
                    (entry_metric as f64 / root_total_metric as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let bar_rect = Rect::from_min_max(
                    Pos2::new(cols.bar.left() + 8.0, cy - 5.0),
                    Pos2::new(cols.bar.right() - 8.0, cy + 5.0),
                );
                if bar_rect.width() > 8.0 {
                    match entry.status {
                        LiveItemStatus::Scanning => {
                            painter.rect_filled(bar_rect, CornerRadius::same(3), palette.bar_track);
                            if ratio > 0.0 && !is_mft_mode {
                                let fill_w = (bar_rect.width() * ratio as f32).max(2.0);
                                let fill = Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(fill_w, bar_rect.height()),
                                );
                                painter.rect_filled(
                                    fill,
                                    CornerRadius::same(3),
                                    depth_bar_color(1, ratio as f32).linear_multiply(0.55),
                                );
                            }
                            draw_pacman_progress(
                                &painter,
                                bar_rect,
                                time_secs,
                                row_idx,
                                bg,
                                palette.folder_icon,
                            );
                        }
                        LiveItemStatus::Queued => {
                            painter.text(
                                Pos2::new(bar_rect.left(), cy),
                                Align2::LEFT_CENTER,
                                "Bekliyor...",
                                FontId::proportional(10.5),
                                palette.text_muted,
                            );
                        }
                        LiveItemStatus::AccessDenied => {
                            painter.text(
                                Pos2::new(bar_rect.left(), cy),
                                Align2::LEFT_CENTER,
                                "Erişim yok",
                                FontId::proportional(10.5),
                                palette.warning_text,
                            );
                        }
                        LiveItemStatus::Done => {
                            painter.rect_filled(bar_rect, CornerRadius::same(3), palette.bar_track);
                            if ratio > 0.0 {
                                let fill_w = (bar_rect.width() * ratio as f32).max(2.0);
                                let fill = Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(fill_w, bar_rect.height()),
                                );
                                painter.rect_filled(
                                    fill,
                                    CornerRadius::same(3),
                                    depth_bar_color(1, ratio as f32),
                                );
                            }
                        }
                    }
                }

                // Percentage column
                let pct_str = if entry_metric > 0 && root_total_metric > 0 {
                    format_percentage(ratio * 100.0)
                } else {
                    "—".to_string()
                };
                painter.text(
                    Pos2::new(cols.pct.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    pct_str,
                    FontId::monospace(11.0),
                    palette.text_secondary,
                );

                // Allocated & Logical columns
                let (alloc_text, log_text) = if entry.is_dir && is_mft_mode && entry.allocated_size == 0 {
                    ("...".to_string(), "...".to_string())
                } else {
                    (
                        format_bytes(entry.allocated_size),
                        format_bytes(entry.logical_size),
                    )
                };
                painter.text(
                    Pos2::new(cols.allocated.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    alloc_text,
                    FontId::monospace(11.5),
                    if size_metric == SizeMetric::Allocated {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    },
                );
                painter.text(
                    Pos2::new(cols.logical.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    log_text,
                    FontId::monospace(11.5),
                    if size_metric == SizeMetric::Logical {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    },
                );

                // Item count column
                let items_text = if entry.is_dir {
                    let total = entry.file_count.saturating_add(entry.dir_count);
                    if total > 0 {
                        format_count(total)
                    } else if entry.status == LiveItemStatus::Scanning {
                        "...".to_string()
                    } else {
                        "0".to_string()
                    }
                } else {
                    "—".to_string()
                };
                painter.text(
                    Pos2::new(cols.items.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    items_text,
                    FontId::monospace(11.0),
                    palette.text_secondary,
                );

                // Last modified column
                painter.text(
                    Pos2::new(cols.mtime.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    format_mtime(entry.mtime),
                    FontId::monospace(11.0),
                    palette.text_muted,
                );
            }
        });
}

/// Draws a crisp WinDirStat-inspired animated Pac-Man indicator gliding across `bar_rect`
/// to show active background directory traversal.
fn draw_pacman_progress(
    painter: &egui::Painter,
    bar_rect: Rect,
    time_secs: f64,
    phase_seed: usize,
    mouth_bg: Color32,
    body_color: Color32,
) {
    let radius = 5.5_f32;
    let travel = (bar_rect.width() - radius * 2.0).max(0.0);
    let phase = (time_secs * 0.55 + (phase_seed as f64) * 0.19) % 2.0;
    let (norm_x, facing_right) = if phase <= 1.0 {
        (phase as f32, true)
    } else {
        ((2.0 - phase) as f32, false)
    };
    let cx = bar_rect.left() + radius + travel * norm_x;
    let cy = bar_rect.center().y;
    let center = Pos2::new(cx, cy);

    painter.circle_filled(center, radius, body_color);
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(0.8_f32, Color32::from_black_alpha(110)),
    );

    // Smooth chomping mouth triangle
    let mouth_open = ((time_secs * 10.0 + (phase_seed as f64) * 1.1).sin().abs() as f32) * 0.72;
    if mouth_open > 0.08 {
        let dir = if facing_right { 1.0_f32 } else { -1.0_f32 };
        let half_angle = mouth_open * 0.65;
        let reach = radius + 1.5;
        let p1 = Pos2::new(
            cx + dir * reach * half_angle.cos(),
            cy - reach * half_angle.sin(),
        );
        let p2 = Pos2::new(
            cx + dir * reach * half_angle.cos(),
            cy + reach * half_angle.sin(),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![center, p1, p2],
            mouth_bg,
            Stroke::NONE,
        ));
    }
}

fn show_empty_state(ui: &mut egui::Ui, palette: ThemePalette, is_scanning: bool) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(40.0);
            if is_scanning {
                ui.spinner();
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Disk taranıyor, sonuçlar hazırlanıyor...")
                        .size(14.0)
                        .color(palette.text_primary),
                );
            } else {
                ui.label(
                    RichText::new("Disk Alanı Analizine Başlayın")
                        .strong()
                        .size(16.0)
                        .color(palette.text_primary),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Üst araç çubuğundan bir sürücü veya klasör seçip 'Tara' düğmesine basın.",
                    )
                    .size(12.5)
                    .color(palette.text_secondary),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(
                        "İpucu: Ok tuşları ile gezinebilir, Sağ/Sol ok ile klasörleri açıp kapatabilir, Shift+Enter ile klasöre yakınlaşabilirsiniz.",
                    )
                    .size(11.5)
                    .color(palette.text_muted),
                );
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn show_directory_tree(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    tree_model: &mut TreeViewModel,
    scroll_state: &mut TreeScrollState,
    size_metric: SizeMetric,
    search_focused: bool,
    busy_modifying: bool,
    out_file_cmd: &mut Option<FileCommand>,
) -> Option<SortColumn> {
    // Handle keyboard navigation when no text input holds focus.
    if !search_focused && !tree_model.visible_rows().is_empty() {
        let page_rows = ((scroll_state.last_viewport_h / ROW_HEIGHT).floor() as usize).max(5);
        ui.input(|i| {
            if i.key_pressed(Key::ArrowDown) {
                tree_model.select_next();
            } else if i.key_pressed(Key::ArrowUp) {
                tree_model.select_prev();
            } else if i.key_pressed(Key::ArrowRight) {
                tree_model.handle_key_right(arena);
            } else if i.key_pressed(Key::ArrowLeft) {
                tree_model.handle_key_left(arena);
            } else if i.key_pressed(Key::PageDown) {
                tree_model.select_page_down(page_rows);
            } else if i.key_pressed(Key::PageUp) {
                tree_model.select_page_up(page_rows);
            } else if i.key_pressed(Key::Home) {
                tree_model.select_first();
            } else if i.key_pressed(Key::End) {
                tree_model.select_last();
            } else if i.key_pressed(Key::Enter) {
                tree_model.handle_key_enter(arena, i.modifiers.shift);
            } else if i.key_pressed(Key::Backspace) {
                tree_model.zoom_out(arena);
            }
        });
    }

    // Column Header Bar (clickable for dynamic sorting)
    let mut sort_clicked: Option<SortColumn> = None;
    let header_rect = ui
        .allocate_space(Vec2::new(ui.available_width(), HEADER_HEIGHT))
        .1;
    {
        let painter = ui.painter();
        painter.rect_filled(header_rect, 0.0, palette.bg_canvas);
        painter.line_segment(
            [header_rect.left_bottom(), header_rect.right_bottom()],
            Stroke::new(1.0_f32, palette.border_subtle),
        );

        let cols = TreeColumns::compute(header_rect);
        let active_col = tree_model.sort_column();
        let active_desc = tree_model.sort_descending();
        let metric_col: SortColumn = size_metric.into();

        let headers = [
            (cols.name, "Ad", SortColumn::Name, Align2::LEFT_CENTER),
            (cols.bar, "Kullanım", metric_col, Align2::LEFT_CENTER),
            (cols.pct, "%", metric_col, Align2::RIGHT_CENTER),
            (
                cols.allocated,
                "Diskteki",
                SortColumn::AllocatedSize,
                Align2::RIGHT_CENTER,
            ),
            (
                cols.logical,
                "Mantıksal",
                SortColumn::LogicalSize,
                Align2::RIGHT_CENTER,
            ),
            (
                cols.items,
                "Öğeler",
                SortColumn::ItemCount,
                Align2::RIGHT_CENTER,
            ),
            (
                cols.mtime,
                "Son Değiştirilme",
                SortColumn::Mtime,
                Align2::RIGHT_CENTER,
            ),
        ];

        for (idx, (rect, label, col_kind, align)) in headers.into_iter().enumerate() {
            let id = ui.scope_id().with(("tree_col_hdr", idx));
            let resp = ui.interact(rect, id, Sense::click());
            if resp.hovered() {
                painter.rect_filled(rect, 0.0, palette.row_hover);
            }
            if resp.clicked() {
                sort_clicked = Some(col_kind);
            }

            let is_active = active_col == col_kind && !matches!(idx, 1 | 2);
            let is_pct_active = idx == 2 && active_col == metric_col;

            let text = if is_active || is_pct_active {
                let arrow = if active_desc {
                    icons::SORT_DESC
                } else {
                    icons::SORT_ASC
                };
                format!("{label} {arrow}")
            } else {
                label.to_string()
            };
            let color = if is_active || is_pct_active {
                palette.accent
            } else {
                palette.text_secondary
            };

            let pos = match align {
                Align2::LEFT_CENTER => Pos2::new(rect.left() + 8.0, rect.center().y),
                _ => Pos2::new(rect.right() - 8.0, rect.center().y),
            };
            painter.text(pos, align, text, FontId::proportional(11.5), color);

            if idx > 0 {
                painter.line_segment(
                    [
                        Pos2::new(rect.left(), rect.top() + 5.0),
                        Pos2::new(rect.left(), rect.bottom() - 5.0),
                    ],
                    Stroke::new(1.0_f32, palette.border_subtle),
                );
            }
        }
    }

    let row_count = tree_model.visible_rows().len();
    if row_count == 0 {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Arama ölçütüne uyan dosya veya klasör bulunamadı.")
                    .size(12.5)
                    .color(palette.text_muted),
            );
        });
        return sort_clicked;
    }

    let mut scroll_area = egui::ScrollArea::vertical()
        .id_salt("virtual_dir_tree_scroll")
        .auto_shrink([false, false]);

    if tree_model.take_pending_scroll_to_selected()
        && let Some(sel_idx) = tree_model.selected_row_idx()
    {
        let row_top = sel_idx as f32 * ROW_HEIGHT;
        let row_bottom = row_top + ROW_HEIGHT;
        let view_h = scroll_state.last_viewport_h.max(ROW_HEIGHT * 6.0);
        let cur_y = scroll_state.last_offset_y;

        if row_top < cur_y {
            scroll_area = scroll_area.vertical_scroll_offset(row_top);
        } else if row_bottom > cur_y + view_h {
            scroll_area = scroll_area.vertical_scroll_offset((row_bottom - view_h).max(0.0));
        }
    }

    let mut action_toggle_row: Option<usize> = None;
    let mut action_select_row: Option<usize> = None;
    let mut action_toggle_select: Option<NodeId> = None;
    let mut action_range_select: Option<(usize, bool)> = None;
    let mut action_context_select: Option<NodeId> = None;
    let mut action_zoom_dir: Option<NodeId> = None;

    let selected_node = tree_model.selected();
    let root_node = tree_model.root_node();
    let arena_root = arena.root();
    let can_zoom_out = root_node.is_some() && root_node != arena_root;
    let root_extra_space = arena.active_virtual_space_bytes(size_metric);

    let scroll_output = scroll_area.show_rows(ui, ROW_HEIGHT, row_count, |ui, row_range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let visible_rows = tree_model.visible_rows();

        for row_idx in row_range {
            let row = visible_rows[row_idx];
            let node = &arena[row.node_id];
            let is_selected = tree_model.is_node_selected(row.node_id);
            let is_primary = selected_node == Some(row.node_id);

            let (rect, resp) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), ROW_HEIGHT),
                Sense::click(),
            );

            let cols = TreeColumns::compute(rect);
            let indent_x = cols.name.left() + 8.0 + (row.depth as f32) * INDENT_STEP;
            let arrow_rect = Rect::from_min_size(
                Pos2::new(indent_x, rect.top()),
                Vec2::new(16.0, rect.height()),
            );

            if resp.clicked() {
                let (cmd_held, shift_held) =
                    ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                let clicked_arrow = row.has_children
                    && !cmd_held
                    && !shift_held
                    && resp
                        .interact_pointer_pos()
                        .is_some_and(|p| arrow_rect.expand(3.0).contains(p));
                if clicked_arrow {
                    action_toggle_row = Some(row_idx);
                    action_select_row = Some(row_idx);
                } else if shift_held {
                    action_range_select = Some((row_idx, cmd_held));
                } else if cmd_held {
                    action_toggle_select = Some(row.node_id);
                } else {
                    action_select_row = Some(row_idx);
                }
            }
            if resp.secondary_clicked() {
                action_context_select = Some(row.node_id);
            }
            if resp.double_clicked() {
                let shift_held = ui.input(|i| i.modifiers.shift);
                if shift_held && node.is_dir() && row.node_id != root_node {
                    action_zoom_dir = Some(row.node_id);
                } else if row.has_children {
                    action_toggle_row = Some(row_idx);
                }
            }

            let bg = if is_selected {
                palette.row_selected
            } else if resp.hovered() {
                palette.row_hover
            } else if row_idx % 2 == 1 {
                palette.row_alt
            } else {
                palette.bg_surface
            };

            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, bg);
            if is_primary && tree_model.selection_count() > 1 {
                let accent_bar = Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height()));
                painter.rect_filled(accent_bar, 0.0, palette.accent);
            }

            if row.depth > 0 {
                let guide_color = palette.border_subtle.linear_multiply(0.55);
                for d in 0..row.depth {
                    let gx = cols.name.left() + 15.0 + (d as f32) * INDENT_STEP;
                    if gx < cols.name.right() - 12.0 {
                        painter.line_segment(
                            [Pos2::new(gx, rect.top()), Pos2::new(gx, rect.bottom())],
                            Stroke::new(1.0_f32, guide_color),
                        );
                    }
                }
            }

            let cy = rect.center().y;

            if row.has_children && arrow_rect.right() < cols.name.right() {
                let tri_color = if resp.hovered() {
                    palette.text_primary
                } else {
                    palette.text_secondary
                };
                draw_disclosure_arrow(&painter, arrow_rect.center(), row.is_expanded, tri_color);
            }

            let icon_center = Pos2::new(indent_x + 24.0, cy);
            if icon_center.x + 8.0 < cols.name.right() {
                if node.is_virtual() {
                    draw_virtual_icon(&painter, icon_center, palette.virtual_icon);
                } else if node.is_dir() {
                    draw_folder_icon(&painter, icon_center, palette.folder_icon, row.is_expanded);
                } else {
                    let ext_col = extension_color(arena.extension(row.node_id));
                    draw_file_icon(&painter, icon_center, palette.file_icon, ext_col);
                }
            }

            let name_left = indent_x + 35.0;
            if name_left < cols.name.right() - 4.0 {
                let name_clip = Rect::from_min_max(
                    Pos2::new(name_left, rect.top()),
                    Pos2::new(cols.name.right() - 6.0, rect.bottom()),
                );
                let name_str = arena.name(row.node_id);
                let name_color = if node.flags.contains(NodeFlags::ACCESS_DENIED) {
                    palette.warning_text
                } else if node.is_virtual() {
                    palette.virtual_icon
                } else if node.is_hard_link_dup() || node.flags.contains(NodeFlags::HIDDEN) {
                    palette.text_secondary
                } else {
                    palette.text_primary
                };

                let mut display_name = name_str.to_string();
                if node.is_hard_link_dup() {
                    display_name.push_str("  [Hard Link]");
                } else if node.flags.contains(NodeFlags::CLOUD_PLACEHOLDER) {
                    display_name.push_str("  [Bulut]");
                } else if node.flags.contains(NodeFlags::REPARSE_POINT) {
                    display_name.push_str("  [Link]");
                } else if node.flags.contains(NodeFlags::ACCESS_DENIED) {
                    display_name.push_str("  [Erişim Yok]");
                }

                let font = if node.is_dir() && row.depth == 0 {
                    FontId::proportional(12.5)
                } else {
                    FontId::proportional(12.0)
                };
                painter.with_clip_rect(name_clip).text(
                    Pos2::new(name_left, cy),
                    Align2::LEFT_CENTER,
                    display_name,
                    font,
                    name_color,
                );
            }

            // Parent-relative percentage calculation (accounting for active virtual space nodes under root)
            let node_size = size_metric.node_size(node);
            let parent_size = if row.node_id == root_node || node.parent.is_none() {
                node_size
            } else if node.parent == arena_root && root_extra_space > 0 {
                size_metric
                    .node_size(&arena[node.parent])
                    .saturating_add(root_extra_space)
            } else {
                size_metric.node_size(&arena[node.parent])
            };
            let ratio = if row.node_id == root_node {
                1.0_f64
            } else if parent_size > 0 {
                (node_size as f64 / parent_size as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let pct = ratio * 100.0;

            let bar_outer = Rect::from_min_max(
                Pos2::new(cols.bar.left() + 6.0, cy - 6.0),
                Pos2::new(cols.bar.right() - 6.0, cy + 6.0),
            );
            painter.rect_filled(bar_outer, CornerRadius::same(2), palette.bar_track);
            if ratio > 0.0 {
                let fill_w = (bar_outer.width() * ratio as f32).max(2.0);
                let fill_rect =
                    Rect::from_min_size(bar_outer.min, Vec2::new(fill_w, bar_outer.height()));
                let bar_color = if node.is_virtual() {
                    palette.virtual_icon
                } else {
                    depth_bar_color(row.depth, ratio as f32)
                };
                painter.rect_filled(fill_rect, CornerRadius::same(2), bar_color);
            }
            painter.rect_stroke(
                bar_outer,
                CornerRadius::same(2),
                Stroke::new(0.6_f32, palette.border_subtle),
                egui::StrokeKind::Inside,
            );

            painter.text(
                Pos2::new(cols.pct.right() - 8.0, cy),
                Align2::RIGHT_CENTER,
                format_percentage(pct),
                FontId::monospace(11.5),
                palette.text_secondary,
            );

            let alloc_color = if size_metric == SizeMetric::Allocated {
                palette.text_primary
            } else {
                palette.text_secondary
            };
            painter.text(
                Pos2::new(cols.allocated.right() - 8.0, cy),
                Align2::RIGHT_CENTER,
                format_bytes(node.allocated_size),
                FontId::monospace(11.5),
                alloc_color,
            );

            let logical_color = if size_metric == SizeMetric::Logical {
                palette.text_primary
            } else {
                palette.text_secondary
            };
            painter.text(
                Pos2::new(cols.logical.right() - 8.0, cy),
                Align2::RIGHT_CENTER,
                format_bytes(node.logical_size),
                FontId::monospace(11.5),
                logical_color,
            );

            let items_text = if node.is_dir() {
                format_count(node.file_count as u64 + node.dir_count as u64)
            } else {
                "—".to_string()
            };
            painter.text(
                Pos2::new(cols.items.right() - 8.0, cy),
                Align2::RIGHT_CENTER,
                items_text,
                FontId::monospace(11.0),
                palette.text_secondary,
            );

            painter.text(
                Pos2::new(cols.mtime.right() - 8.0, cy),
                Align2::RIGHT_CENTER,
                format_mtime(node.mtime),
                FontId::monospace(11.0),
                palette.text_muted,
            );

            resp.context_menu(|ui| {
                let menu_targets = if tree_model.is_node_selected(row.node_id) {
                    tree_model.selected_nodes()
                } else {
                    vec![row.node_id]
                };
                show_node_context_menu(
                    ui,
                    palette,
                    arena,
                    row.node_id,
                    &menu_targets,
                    root_node,
                    can_zoom_out,
                    busy_modifying,
                    out_file_cmd,
                );
            });

            if resp.hovered() {
                resp.on_hover_ui(|ui| {
                    ui.label(RichText::new(arena.name(row.node_id)).strong());
                    ui.label(
                        RichText::new(arena.full_path_string(row.node_id))
                            .monospace()
                            .size(11.0)
                            .color(palette.text_secondary),
                    );
                    ui.separator();
                    ui.label(format!("Diskteki: {}", format_bytes(node.allocated_size)));
                    ui.label(format!("Mantıksal: {}", format_bytes(node.logical_size)));
                    if node.is_dir() {
                        ui.label(format!(
                            "İçerik: {} dosya, {} klasör",
                            format_count(node.file_count as u64),
                            format_count(node.dir_count as u64)
                        ));
                    }
                    if node.mtime > 0 {
                        ui.label(format!("Son değiştirilme: {}", format_mtime(node.mtime)));
                    }
                });
            }
        }
    });

    scroll_state.last_offset_y = scroll_output.state.clamped_offset().y;
    scroll_state.last_viewport_h = scroll_output.inner_rect.height();

    if let Some((row_idx, additive)) = action_range_select {
        tree_model.select_visible_row_range(row_idx, additive);
    } else if let Some(node_id) = action_toggle_select {
        tree_model.toggle_select_node(node_id);
    } else if let Some(node_id) = action_context_select {
        tree_model.prepare_context_menu_selection(node_id);
    } else if let Some(row_idx) = action_select_row {
        tree_model.select_row(row_idx);
    }
    if let Some(row_idx) = action_toggle_row {
        tree_model.toggle_expand_at(row_idx, arena);
    }
    if let Some(dir_id) = action_zoom_dir {
        tree_model.zoom_into(dir_id, arena);
    }

    sort_clicked
}

/// Renders the upgraded flat "En Büyük Dosyalar" tab with scope controls, sortable columns
/// (including Extension & Full Path), and live Treemap/Tree cross-navigation.
#[allow(clippy::too_many_arguments)]
fn show_top_files_table(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    top_files: &[NodeId],
    flat_state: &FlatViewState,
    selected_ext: Option<ExtId>,
    tree_model: &TreeViewModel,
    size_metric: SizeMetric,
    busy_modifying: bool,
    actions: &mut MainPaneActions,
) -> FlatNavigation {
    let mut nav = FlatNavigation::default();
    let selected_node = tree_model.selected();

    // Compact controls strip: Scope preset + Selected extension filter + Locate in Tree button
    egui::Frame::NONE
        .fill(palette.bg_canvas)
        .inner_margin(Margin::symmetric(8, 4))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new("Kapsam:")
                        .size(11.5)
                        .color(palette.text_secondary),
                );
                for scope in [
                    FlatFileScope::Top1000,
                    FlatFileScope::Top10000,
                    FlatFileScope::All,
                ] {
                    let is_sel = flat_state.scope == scope;
                    if ui
                        .selectable_label(is_sel, RichText::new(scope.label_tr()).size(11.5))
                        .clicked()
                        && !is_sel
                    {
                        actions.flat_scope_changed = Some(scope);
                    }
                }

                if let Some(ext_id) = selected_ext {
                    ui.separator();
                    let label = format_ext_label(ext_id, arena.extensions().resolve(ext_id));
                    let mut checked = flat_state.filter_by_selected_ext;
                    if ui
                        .checkbox(&mut checked, format!("Yalnızca {label}"))
                        .changed()
                    {
                        actions.flat_ext_filter_toggled = Some(checked);
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if let Some(sel_id) = selected_node
                        && sel_id.is_some()
                        && sel_id.index() < arena.len()
                        && !arena[sel_id].is_dir()
                        && ui
                            .small_button(format!("{} Ağaçta Göster", icons::FOLDER_OPEN))
                            .on_hover_text("Seçili dosyayı Dizin Ağacı sekmesinde aç")
                            .clicked()
                    {
                        nav.jump_to_tree = Some(sel_id);
                    }
                    ui.label(
                        RichText::new("Tıkla: Treemap'te vurgula · Çift tıkla: Ağaçta git")
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                });
            });
        });

    if top_files.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Gösterilecek dosya bulunamadı.")
                    .size(12.5)
                    .color(palette.text_muted),
            );
        });
        return nav;
    }

    let (clicked_sort, table_nav) = render_flat_node_table(
        ui,
        "top_files_virtual_scroll",
        palette,
        arena,
        top_files,
        flat_state.sort_col,
        flat_state.sort_desc,
        tree_model,
        size_metric,
        busy_modifying,
        &mut actions.file_command,
    );
    if clicked_sort.is_some() {
        actions.flat_sort_clicked = clicked_sort;
    }
    merge_flat_nav(&mut nav, table_nav);
    nav
}

/// Renders the "Arama Sonuçları" tab with a rich Summary Bar (matched file/dir counts,
/// ancestor-deduplicated total bytes, latency) and virtualized sortable result rows.
#[allow(clippy::too_many_arguments)]
fn show_search_results_table(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    search_active: bool,
    search_busy: bool,
    search_outcome: Option<&SearchOutcome>,
    search_error: Option<&str>,
    sort_col: FlatSortColumn,
    sort_desc: bool,
    tree_model: &TreeViewModel,
    size_metric: SizeMetric,
    busy_modifying: bool,
    actions: &mut MainPaneActions,
) -> FlatNavigation {
    let mut nav = FlatNavigation::default();
    let selected_node = tree_model.selected();

    // Search Results Summary Bar
    egui::Frame::NONE
        .fill(palette.bg_canvas)
        .inner_margin(Margin::symmetric(8, 5))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                if let Some(err) = search_error {
                    ui.label(
                        RichText::new(format!("{} {err}", icons::WARNING))
                            .strong()
                            .size(12.0)
                            .color(palette.danger),
                    );
                } else if search_busy {
                    ui.spinner();
                    ui.label(
                        RichText::new("Aranıyor...")
                            .size(11.5)
                            .color(palette.accent),
                    );
                } else if let Some(out) = search_outcome {
                    let s = &out.summary;
                    ui.label(
                        RichText::new(format!(
                            "{} eşleşme",
                            format_count(s.matched_count as u64)
                        ))
                        .strong()
                        .size(12.0)
                        .color(palette.accent),
                    );
                    ui.label(
                        RichText::new(format!(
                            "({} dosya, {} klasör)",
                            format_count(s.matched_files as u64),
                            format_count(s.matched_dirs as u64),
                        ))
                        .size(11.5)
                        .color(palette.text_secondary),
                    );
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "Toplam Diskteki: {}",
                            format_bytes(s.total_allocated_bytes)
                        ))
                        .strong()
                        .size(11.5)
                        .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(format!(
                            "· Mantıksal: {}",
                            format_bytes(s.total_logical_bytes)
                        ))
                        .size(11.5)
                        .color(palette.text_secondary),
                    );
                    ui.label(
                        RichText::new(format!("· {}", format_duration(s.elapsed)))
                            .monospace()
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "Üst çubuktan arama yapın veya 'Filtreler' ile boyut, uzantı, tür ve tarih süzgeci ekleyin.",
                        )
                        .size(11.5)
                        .color(palette.text_muted),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if search_active
                        && ui
                            .small_button(format!("{} Temizle", icons::CLOSE))
                            .on_hover_text("Arama ve tüm filtreleri temizle")
                            .clicked()
                    {
                        actions.clear_search = true;
                    }
                    if let Some(sel_id) = selected_node
                        && sel_id.is_some()
                        && sel_id.index() < arena.len()
                        && ui
                            .small_button(format!("{} Ağaçta Göster", icons::FOLDER_OPEN))
                            .on_hover_text("Seçili öğeyi Dizin Ağacı'nda aç")
                            .clicked()
                    {
                        nav.jump_to_tree = Some(sel_id);
                    }
                });
            });
        });

    if search_error.is_some() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Arama ifadesini düzeltin (ör. \\.mp4$ veya *.log).")
                    .size(12.5)
                    .color(palette.text_muted),
            );
        });
        return nav;
    }

    if !search_active {
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(32.0);
                ui.label(
                    RichText::new("Anlık Bellek İçi Arama")
                        .strong()
                        .size(14.5)
                        .color(palette.text_primary),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Alt dize, Glob (*.log, node_modules) veya Regex kiplerini; boyut (> 100 MB), uzantı, dosya/klasör türü ve tarih aralığı filtreleriyle birleştirin.",
                    )
                    .size(12.0)
                    .color(palette.text_secondary),
                );
            });
        });
        return nav;
    }

    let matches = search_outcome.map(|o| o.matches.as_slice()).unwrap_or(&[]);
    if matches.is_empty() && !search_busy {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Arama ölçütlerine uyan öğe bulunamadı.")
                    .size(12.5)
                    .color(palette.text_muted),
            );
        });
        return nav;
    }

    let (clicked_sort, table_nav) = render_flat_node_table(
        ui,
        "search_results_virtual_scroll",
        palette,
        arena,
        matches,
        sort_col,
        sort_desc,
        tree_model,
        size_metric,
        busy_modifying,
        &mut actions.file_command,
    );
    if clicked_sort.is_some() {
        actions.search_sort_clicked = clicked_sort;
    }
    merge_flat_nav(&mut nav, table_nav);
    nav
}

fn merge_flat_nav(dst: &mut FlatNavigation, src: FlatNavigation) {
    if src.jump_to_tree.is_some() {
        dst.jump_to_tree = src.jump_to_tree;
    }
    if src.range_select.is_some() {
        dst.range_select = src.range_select;
    }
    if src.toggle_select.is_some() {
        dst.toggle_select = src.toggle_select;
    }
    if src.context_select.is_some() {
        dst.context_select = src.context_select;
    }
    if src.select_and_sync.is_some() {
        dst.select_and_sync = src.select_and_sync;
    }
}

/// Shared virtualized flat table used by both "En Büyük Dosyalar" and "Arama Sonuçları".
#[allow(clippy::too_many_arguments)]
fn render_flat_node_table(
    ui: &mut egui::Ui,
    scroll_id: &str,
    palette: ThemePalette,
    arena: &TreeArena,
    nodes: &[NodeId],
    sort_col: FlatSortColumn,
    sort_desc: bool,
    tree_model: &TreeViewModel,
    size_metric: SizeMetric,
    busy_modifying: bool,
    out_file_cmd: &mut Option<FileCommand>,
) -> (Option<FlatSortColumn>, FlatNavigation) {
    let mut sort_clicked: Option<FlatSortColumn> = None;
    let mut nav = FlatNavigation::default();

    // Sortable Column Header Bar
    let header_rect = ui
        .allocate_space(Vec2::new(ui.available_width(), HEADER_HEIGHT))
        .1;
    {
        let painter = ui.painter();
        painter.rect_filled(header_rect, 0.0, palette.bg_canvas);
        painter.line_segment(
            [header_rect.left_bottom(), header_rect.right_bottom()],
            Stroke::new(1.0_f32, palette.border_subtle),
        );
        let cols = FlatFileColumns::compute(header_rect);
        let font = FontId::proportional(11.5);

        painter.text(
            Pos2::new(cols.rank.right() - 6.0, header_rect.center().y),
            Align2::RIGHT_CENTER,
            "#",
            font.clone(),
            palette.text_secondary,
        );

        let sortable_headers = [
            (cols.name, "Dosya Adı", FlatSortColumn::Name, Align2::LEFT_CENTER),
            (cols.ext, "Uzantı", FlatSortColumn::Extension, Align2::LEFT_CENTER),
            (
                cols.allocated,
                "Diskteki",
                FlatSortColumn::AllocatedSize,
                Align2::RIGHT_CENTER,
            ),
            (
                cols.logical,
                "Mantıksal",
                FlatSortColumn::LogicalSize,
                Align2::RIGHT_CENTER,
            ),
            (
                cols.mtime,
                "Değiştirilme",
                FlatSortColumn::Mtime,
                Align2::RIGHT_CENTER,
            ),
        ];

        for (i, (rect, label, col_kind, align)) in sortable_headers.into_iter().enumerate() {
            let resp = ui.interact(rect, ui.scope_id().with((scroll_id, "hdr", i)), Sense::click());
            if resp.hovered() {
                painter.rect_filled(rect, 0.0, palette.row_hover);
            }
            if resp.clicked() {
                sort_clicked = Some(col_kind);
            }
            let is_active = sort_col == col_kind;
            let text = if is_active {
                let arrow = if sort_desc {
                    icons::SORT_DESC
                } else {
                    icons::SORT_ASC
                };
                format!("{label} {arrow}")
            } else {
                label.to_string()
            };
            let color = if is_active {
                palette.accent
            } else {
                palette.text_secondary
            };
            let pos = match align {
                Align2::LEFT_CENTER => Pos2::new(rect.left() + 6.0, header_rect.center().y),
                _ => Pos2::new(rect.right() - 8.0, header_rect.center().y),
            };
            painter
                .with_clip_rect(rect)
                .text(pos, align, text, font.clone(), color);
            painter.line_segment(
                [
                    Pos2::new(rect.left(), rect.top() + 5.0),
                    Pos2::new(rect.left(), rect.bottom() - 5.0),
                ],
                Stroke::new(1.0_f32, palette.border_subtle),
            );
        }

        // Full Path header (non-sortable)
        painter.line_segment(
            [
                Pos2::new(cols.path.left(), cols.path.top() + 5.0),
                Pos2::new(cols.path.left(), cols.path.bottom() - 5.0),
            ],
            Stroke::new(1.0_f32, palette.border_subtle),
        );
        painter.text(
            Pos2::new(cols.path.left() + 8.0, header_rect.center().y),
            Align2::LEFT_CENTER,
            "Tam Yol",
            font,
            palette.text_secondary,
        );
    }

    let root_node = tree_model.root_node();
    let can_zoom_out = root_node.is_some() && root_node != arena.root();

    egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, nodes.len(), |ui, row_range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for idx in row_range {
                let id = nodes[idx];
                let node = &arena[id];
                let is_selected = tree_model.is_node_selected(id);
                let is_primary = tree_model.selected() == Some(id);

                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::click(),
                );
                if resp.clicked() {
                    let (cmd_held, shift_held) =
                        ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                    if shift_held {
                        nav.range_select = Some((idx, cmd_held));
                    } else if cmd_held {
                        nav.toggle_select = Some(id);
                    } else {
                        nav.select_and_sync = Some(id);
                    }
                }
                if resp.secondary_clicked() {
                    nav.context_select = Some(id);
                }
                if resp.double_clicked() {
                    nav.jump_to_tree = Some(id);
                }

                let bg = if is_selected {
                    palette.row_selected
                } else if resp.hovered() {
                    palette.row_hover
                } else if idx % 2 == 1 {
                    palette.row_alt
                } else {
                    palette.bg_surface
                };
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, bg);
                if is_primary && tree_model.selection_count() > 1 {
                    let accent_bar = Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height()));
                    painter.rect_filled(accent_bar, 0.0, palette.accent);
                }

                let cols = FlatFileColumns::compute(rect);
                let cy = rect.center().y;

                // Rank #
                painter.text(
                    Pos2::new(cols.rank.right() - 6.0, cy),
                    Align2::RIGHT_CENTER,
                    format!("{}", idx + 1),
                    FontId::monospace(10.5),
                    palette.text_muted,
                );

                // Icon/swatch + entry name
                let icon_center = Pos2::new(cols.name.left() + 11.0, cy);
                if node.is_dir() {
                    draw_folder_icon(&painter, icon_center, palette.folder_icon, false);
                } else {
                    let swatch = extension_color(arena.extension(id));
                    let swatch_rect = Rect::from_center_size(icon_center, Vec2::splat(8.5));
                    painter.rect_filled(swatch_rect, CornerRadius::same(2), swatch);
                }

                let name_clip = Rect::from_min_max(
                    Pos2::new(cols.name.left() + 22.0, rect.top()),
                    Pos2::new(cols.name.right() - 4.0, rect.bottom()),
                );
                painter.with_clip_rect(name_clip).text(
                    Pos2::new(name_clip.left(), cy),
                    Align2::LEFT_CENTER,
                    arena.name(id),
                    FontId::proportional(12.0),
                    palette.text_primary,
                );

                // Extension / Kind badge
                let (ext_label, ext_color) = if node.is_dir() {
                    ("[Klasör]".to_string(), palette.folder_icon)
                } else {
                    let ext_str = arena.extension(id);
                    (
                        format_ext_label(node.ext_id, ext_str),
                        extension_color(ext_str),
                    )
                };
                let ext_clip = Rect::from_min_max(
                    Pos2::new(cols.ext.left() + 6.0, rect.top()),
                    Pos2::new(cols.ext.right() - 4.0, rect.bottom()),
                );
                painter.with_clip_rect(ext_clip).text(
                    Pos2::new(ext_clip.left(), cy),
                    Align2::LEFT_CENTER,
                    ext_label,
                    FontId::monospace(11.0),
                    ext_color,
                );

                // Allocated size
                painter.text(
                    Pos2::new(cols.allocated.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    format_bytes(node.allocated_size),
                    FontId::monospace(11.5),
                    if size_metric == SizeMetric::Allocated {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    },
                );

                // Logical size
                painter.text(
                    Pos2::new(cols.logical.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    format_bytes(node.logical_size),
                    FontId::monospace(11.5),
                    if size_metric == SizeMetric::Logical {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    },
                );

                // Last modified timestamp
                painter.text(
                    Pos2::new(cols.mtime.right() - 8.0, cy),
                    Align2::RIGHT_CENTER,
                    format_mtime(node.mtime),
                    FontId::monospace(11.0),
                    palette.text_muted,
                );

                // Full path
                let full_path = arena.full_path_string(id);
                let path_clip = Rect::from_min_max(
                    Pos2::new(cols.path.left() + 8.0, rect.top()),
                    Pos2::new(cols.path.right() - 6.0, rect.bottom()),
                );
                painter.with_clip_rect(path_clip).text(
                    Pos2::new(path_clip.left(), cy),
                    Align2::LEFT_CENTER,
                    &full_path,
                    FontId::monospace(11.0),
                    palette.text_secondary,
                );

                resp.context_menu(|ui| {
                    let menu_targets = if tree_model.is_node_selected(id) {
                        tree_model.selected_nodes()
                    } else {
                        vec![id]
                    };
                    show_node_context_menu(
                        ui,
                        palette,
                        arena,
                        id,
                        &menu_targets,
                        root_node,
                        can_zoom_out,
                        busy_modifying,
                        out_file_cmd,
                    );
                });

                if resp.hovered() {
                    resp.on_hover_ui(|ui| {
                        ui.label(RichText::new(arena.name(id)).strong());
                        ui.label(
                            RichText::new(&full_path)
                                .monospace()
                                .size(11.0)
                                .color(palette.text_secondary),
                        );
                        ui.separator();
                        ui.label(format!("Diskteki: {}", format_bytes(node.allocated_size)));
                        ui.label(format!("Mantıksal: {}", format_bytes(node.logical_size)));
                        if node.mtime > 0 {
                            ui.label(format!("Değiştirilme: {}", format_mtime(node.mtime)));
                        }
                        ui.label(
                            RichText::new(
                                "Tıkla: Treemap'te vurgula · Çift tıkla: Dizin Ağacı'nda göster",
                            )
                            .size(10.5)
                            .color(palette.text_muted),
                        );
                    });
                }
            }
        });

    (sort_clicked, nav)
}

// --- Column Layout Helpers ---

struct TreeColumns {
    name: Rect,
    bar: Rect,
    pct: Rect,
    allocated: Rect,
    logical: Rect,
    items: Rect,
    mtime: Rect,
}

impl TreeColumns {
    fn compute(row: Rect) -> Self {
        let total = row.width().max(520.0);
        let mtime_w = 122.0_f32.min(total * 0.16);
        let items_w = 74.0_f32.min(total * 0.10);
        let logical_w = 92.0_f32.min(total * 0.12);
        let allocated_w = 94.0_f32.min(total * 0.13);
        let pct_w = 56.0_f32.min(total * 0.08);
        let bar_w = 96.0_f32.min(total * 0.13);
        let name_w =
            (total - mtime_w - items_w - logical_w - allocated_w - pct_w - bar_w).max(160.0);

        let x0 = row.left();
        let x1 = x0 + name_w;
        let x2 = x1 + bar_w;
        let x3 = x2 + pct_w;
        let x4 = x3 + allocated_w;
        let x5 = x4 + logical_w;
        let x6 = x5 + items_w;
        let x7 = row.right();

        Self {
            name: Rect::from_min_max(Pos2::new(x0, row.top()), Pos2::new(x1, row.bottom())),
            bar: Rect::from_min_max(Pos2::new(x1, row.top()), Pos2::new(x2, row.bottom())),
            pct: Rect::from_min_max(Pos2::new(x2, row.top()), Pos2::new(x3, row.bottom())),
            allocated: Rect::from_min_max(Pos2::new(x3, row.top()), Pos2::new(x4, row.bottom())),
            logical: Rect::from_min_max(Pos2::new(x4, row.top()), Pos2::new(x5, row.bottom())),
            items: Rect::from_min_max(Pos2::new(x5, row.top()), Pos2::new(x6, row.bottom())),
            mtime: Rect::from_min_max(Pos2::new(x6, row.top()), Pos2::new(x7, row.bottom())),
        }
    }
}

struct FlatFileColumns {
    rank: Rect,
    name: Rect,
    ext: Rect,
    allocated: Rect,
    logical: Rect,
    mtime: Rect,
    path: Rect,
}

impl FlatFileColumns {
    fn compute(row: Rect) -> Self {
        let total = row.width().max(560.0);
        let rank_w = 42.0;
        let ext_w = 72.0;
        let alloc_w = 88.0;
        let log_w = 86.0;
        let mtime_w = 114.0;
        let rem = (total - rank_w - ext_w - alloc_w - log_w - mtime_w).max(180.0);
        let name_w = (rem * 0.38).clamp(130.0, 290.0);

        let x0 = row.left();
        let x1 = x0 + rank_w;
        let x2 = x1 + name_w;
        let x3 = x2 + ext_w;
        let x4 = x3 + alloc_w;
        let x5 = x4 + log_w;
        let x6 = x5 + mtime_w;
        let x7 = row.right();

        Self {
            rank: Rect::from_min_max(Pos2::new(x0, row.top()), Pos2::new(x1, row.bottom())),
            name: Rect::from_min_max(Pos2::new(x1, row.top()), Pos2::new(x2, row.bottom())),
            ext: Rect::from_min_max(Pos2::new(x2, row.top()), Pos2::new(x3, row.bottom())),
            allocated: Rect::from_min_max(Pos2::new(x3, row.top()), Pos2::new(x4, row.bottom())),
            logical: Rect::from_min_max(Pos2::new(x4, row.top()), Pos2::new(x5, row.bottom())),
            mtime: Rect::from_min_max(Pos2::new(x5, row.top()), Pos2::new(x6, row.bottom())),
            path: Rect::from_min_max(Pos2::new(x6, row.top()), Pos2::new(x7, row.bottom())),
        }
    }
}

// --- Crisp Vector Icons (DPI-independent, no missing glyph issues) ---

fn draw_disclosure_arrow(painter: &egui::Painter, center: Pos2, expanded: bool, color: Color32) {
    let pts = if expanded {
        vec![
            Pos2::new(center.x - 4.0, center.y - 2.0),
            Pos2::new(center.x + 4.0, center.y - 2.0),
            Pos2::new(center.x, center.y + 3.0),
        ]
    } else {
        vec![
            Pos2::new(center.x - 2.0, center.y - 4.0),
            Pos2::new(center.x + 3.0, center.y),
            Pos2::new(center.x - 2.0, center.y + 4.0),
        ]
    };
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn draw_folder_icon(painter: &egui::Painter, center: Pos2, color: Color32, expanded: bool) {
    let tab = Rect::from_min_size(
        Pos2::new(center.x - 6.5, center.y - 5.5),
        Vec2::new(5.5, 2.6),
    );
    let body = Rect::from_min_size(
        Pos2::new(center.x - 6.5, center.y - 3.5),
        Vec2::new(13.0, 9.0),
    );
    painter.rect_filled(tab, CornerRadius::same(2), color.linear_multiply(0.92));
    let body_color = if expanded {
        color
    } else {
        color.linear_multiply(0.86)
    };
    painter.rect_filled(body, CornerRadius::same(2), body_color);
}

fn draw_file_icon(painter: &egui::Painter, center: Pos2, base: Color32, accent: Color32) {
    let body = Rect::from_center_size(center, Vec2::new(10.0, 12.5));
    painter.rect_filled(body, CornerRadius::same(2), base.linear_multiply(0.28));
    painter.rect_stroke(
        body,
        CornerRadius::same(2),
        Stroke::new(1.0_f32, base),
        egui::StrokeKind::Inside,
    );
    let stripe = Rect::from_min_max(
        Pos2::new(body.left() + 1.5, body.bottom() - 3.5),
        Pos2::new(body.right() - 1.5, body.bottom() - 1.5),
    );
    painter.rect_filled(stripe, CornerRadius::same(1), accent);
}

fn draw_virtual_icon(painter: &egui::Painter, center: Pos2, color: Color32) {
    painter.circle_stroke(center, 5.5, Stroke::new(1.4_f32, color));
    painter.circle_filled(center, 2.0, color);
}

fn pane_tab_button(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    selected: bool,
    icon_glyph: &'static str,
    label: &str,
    fg_color: Color32,
) -> bool {
    let btn = egui::Button::new((
        icons::tinted(icon_glyph, 13.5, fg_color),
        RichText::new(label)
            .size(12.5)
            .strong()
            .color(if selected {
                palette.text_primary
            } else {
                fg_color
            }),
    ))
    .fill(if selected {
        palette.accent_soft
    } else {
        Color32::TRANSPARENT
    })
    .stroke(Stroke::new(
        1.0_f32,
        if selected {
            palette.accent.linear_multiply(0.5)
        } else {
            Color32::TRANSPARENT
        },
    ))
    .corner_radius(CornerRadius::same(5))
    .min_size(Vec2::new(0.0, 26.0));
    ui.add(btn).clicked()
}
