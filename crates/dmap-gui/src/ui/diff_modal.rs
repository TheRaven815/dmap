//! Native OS Snapshot Comparison (Diff) window: compare two `.dmap` snapshots (or a `.dmap`
//! snapshot against the currently loaded live scan) and visualize per-directory growth/shrink
//! (`+GB / -GB`). Draggable outside the main window.

use std::path::PathBuf;

use dmap_core::{
    DiffOptions, DiffSortColumn, DiffStatus, LoadedSnapshot, SizeMetric, SnapshotDiff, TreeArena,
    compute_snapshot_diff, export_diff_csv, export_diff_json, load_snapshot, parse_size_input,
};
use eframe::egui::{self, Align, Color32, CornerRadius, Key, Layout, Margin, RichText, Stroke, Vec2};

use crate::colors::ThemePalette;
use crate::format::{format_bytes, format_count, format_signed_bytes};
use crate::icon::shared_window_icon;
use crate::icons;

/// Persistent state for the Snapshot Diff modal window.
#[derive(Default)]
pub struct DiffModalState {
    pub open: bool,
    pub before_label: String,
    pub before_snapshot: Option<LoadedSnapshot>,
    pub after_label: String,
    pub after_snapshot: Option<LoadedSnapshot>,
    pub use_live_as_after: bool,
    pub include_files: bool,
    pub min_delta_text: String,
    pub filter_text: String,
    pub sort_col: DiffSortColumn,
    pub sort_desc: bool,
    pub diff: Option<SnapshotDiff>,
    pub error: Option<String>,
    pub export_notice: Option<String>,
}

impl DiffModalState {
    pub fn new() -> Self {
        Self {
            min_delta_text: "1MB".to_string(),
            sort_col: DiffSortColumn::AbsDelta,
            sort_desc: true,
            ..Self::default()
        }
    }

    /// Recomputes `self.diff` using the selected before & after sources.
    pub fn recompute(&mut self, live_arena: Option<&TreeArena>, metric: SizeMetric) {
        self.error = None;
        self.export_notice = None;
        let Some(before) = self.before_snapshot.as_ref() else {
            self.diff = None;
            return;
        };
        let after_arena = if self.use_live_as_after {
            live_arena
        } else {
            self.after_snapshot.as_ref().map(|s| &s.arena)
        };
        let Some(after) = after_arena else {
            self.diff = None;
            return;
        };

        let min_abs_delta_bytes = match parse_size_input(&self.min_delta_text) {
            Ok(Some(v)) => v,
            Ok(None) => 1,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };

        let mut diff = compute_snapshot_diff(
            &before.arena,
            after,
            &DiffOptions {
                metric,
                include_files: self.include_files,
                min_abs_delta_bytes,
                ..DiffOptions::default()
            },
        );
        diff.sort_by(self.sort_col, metric, self.sort_desc);
        self.diff = Some(diff);
    }
}

#[derive(Debug, Clone, Copy)]
enum PendingDiffDialog {
    PickBefore,
    PickAfter,
    ExportCsv,
    ExportJson,
}

pub fn show_diff_window(
    ctx: &egui::Context,
    palette: ThemePalette,
    state: &mut DiffModalState,
    live_arena: Option<&TreeArena>,
    live_label: Option<&str>,
    metric: SizeMetric,
) {
    if !state.open {
        return;
    }

    let mut is_open = state.open;
    let mut needs_recompute = false;
    let mut pending_dialog: Option<PendingDiffDialog> = None;

    let viewport_id = egui::ViewportId::from_hash_of("dmap_diff_viewport");
    let builder = egui::ViewportBuilder::default()
        .with_title("Snapshot Karşılaştırma (Diff) — dmap")
        .with_icon(shared_window_icon())
        .with_inner_size([960.0, 620.0])
        .with_min_inner_size([680.0, 420.0])
        .with_resizable(true);

    let mut render_contents = |ui: &mut egui::Ui| {
        // Source picker row
        egui::Grid::new("diff_source_grid")
            .num_columns(3)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Önceki (Baz):").strong());
                let before_disp = if state.before_label.is_empty() {
                    "— .dmap snapshot seçin —".to_string()
                } else {
                    state.before_label.clone()
                };
                ui.label(RichText::new(before_disp).color(palette.text_secondary));
                if ui
                    .button(format!("{} Seç (.dmap)...", icons::FOLDER_OPEN))
                    .clicked()
                {
                    pending_dialog = Some(PendingDiffDialog::PickBefore);
                }
                ui.end_row();

                ui.label(RichText::new("Sonraki (Güncel):").strong());
                let after_disp = if state.use_live_as_after {
                    format!("Canlı Tarama ({})", live_label.unwrap_or("—"))
                } else if state.after_label.is_empty() {
                    "— .dmap seçin veya mevcut taramayı kullanın —".to_string()
                } else {
                    state.after_label.clone()
                };
                ui.label(RichText::new(after_disp).color(palette.text_secondary));
                ui.horizontal(|ui| {
                    if ui
                        .button(format!("{} Seç (.dmap)...", icons::FOLDER_OPEN))
                        .clicked()
                    {
                        pending_dialog = Some(PendingDiffDialog::PickAfter);
                    }
                    if ui
                        .add_enabled(
                            live_arena.is_some(),
                            egui::Button::new(format!(
                                "{} Mevcut Taramayı Kullan",
                                icons::LIGHTNING
                            )),
                        )
                        .clicked()
                    {
                        state.use_live_as_after = true;
                        needs_recompute = true;
                    }
                });
                ui.end_row();
            });

        ui.add_space(4.0);

        // Controls bar
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(&mut state.include_files, "Dosyaları da göster")
                .changed()
            {
                needs_recompute = true;
            }
            ui.label("Min |Δ|:");
            let min_resp = ui.add(
                egui::TextEdit::singleline(&mut state.min_delta_text)
                    .desired_width(72.0)
                    .hint_text("1MB"),
            );
            if min_resp.lost_focus()
                || ui
                    .button(format!("{} Karşılaştır", icons::REFRESH))
                    .clicked()
            {
                needs_recompute = true;
            }

            ui.separator();
            ui.label("Filtre:");
            ui.add(
                egui::TextEdit::singleline(&mut state.filter_text)
                    .desired_width(160.0)
                    .hint_text("yol ara..."),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if state.diff.is_some() {
                    if ui
                        .button(format!("{} JSON Dışa Aktar", icons::FILE_CODE))
                        .clicked()
                    {
                        pending_dialog = Some(PendingDiffDialog::ExportJson);
                    }
                    if ui
                        .button(format!("{} CSV Dışa Aktar", icons::FILE_CSV))
                        .clicked()
                    {
                        pending_dialog = Some(PendingDiffDialog::ExportCsv);
                    }
                }
            });
        });

        if needs_recompute {
            state.recompute(live_arena, metric);
        }

        if let Some(err) = state.error.as_deref() {
            ui.label(
                RichText::new(format!("{} {err}", icons::WARNING)).color(palette.danger),
            );
        }
        if let Some(msg) = state.export_notice.as_deref() {
            ui.label(
                RichText::new(format!("{} {msg}", icons::CHECK)).color(palette.success),
            );
        }

        ui.separator();

        let Some(diff) = state.diff.as_mut() else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "Karşılaştırmak için önceki ve sonraki .dmap snapshot dosyalarını seçin\n(veya mevcut taramayı sonraki kaynak olarak kullanın).",
                    )
                    .color(palette.text_muted),
                );
            });
            return;
        };

        // Summary strip
        let (before_total, after_total, net_delta) = match metric {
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
        let delta_color = if net_delta > 0 {
            palette.danger
        } else if net_delta < 0 {
            palette.success
        } else {
            palette.text_secondary
        };

        egui::Frame::NONE
            .fill(palette.bg_elevated)
            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Önceki: {}", format_bytes(before_total))).strong(),
                    );
                    ui.label(icons::ARROW_RIGHT);
                    ui.label(
                        RichText::new(format!("Sonraki: {}", format_bytes(after_total))).strong(),
                    );
                    ui.separator();
                    ui.label(
                        RichText::new(format!("Net Fark: {}", format_signed_bytes(net_delta)))
                            .strong()
                            .color(delta_color),
                    );
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{} {} büyüdü   {} {} küçüldü   + {} eklendi   - {} silindi",
                            icons::SORT_ASC,
                            diff.grown_count,
                            icons::SORT_DESC,
                            diff.shrunk_count,
                            diff.added_count,
                            diff.removed_count
                        ))
                        .size(12.0)
                        .color(palette.text_secondary),
                    );
                });
            });

        ui.add_space(4.0);

        // Sort buttons header
        let mut sort_clicked: Option<DiffSortColumn> = None;
        ui.horizontal(|ui| {
            let cols = [
                (DiffSortColumn::Path, "Göreli Yol"),
                (DiffSortColumn::SignedDelta, "Değişim (Δ)"),
                (DiffSortColumn::AbsDelta, "|Δ| Büyüklük"),
                (DiffSortColumn::BeforeSize, "Önceki"),
                (DiffSortColumn::AfterSize, "Sonraki"),
            ];
            ui.label(
                RichText::new("Sırala:")
                    .size(12.0)
                    .color(palette.text_muted),
            );
            for (col, label) in cols {
                let active = state.sort_col == col;
                let text = if active {
                    let arrow = if state.sort_desc {
                        icons::SORT_DESC
                    } else {
                        icons::SORT_ASC
                    };
                    format!("{label} {arrow}")
                } else {
                    label.to_string()
                };
                if ui
                    .selectable_label(active, RichText::new(text).size(12.0))
                    .clicked()
                {
                    sort_clicked = Some(col);
                }
            }
        });

        if let Some(col) = sort_clicked {
            if state.sort_col == col {
                state.sort_desc = !state.sort_desc;
            } else {
                state.sort_col = col;
                state.sort_desc = col != DiffSortColumn::Path;
            }
            diff.sort_by(state.sort_col, metric, state.sort_desc);
        }

        // Filter matching indices
        let needle = state.filter_text.trim().to_ascii_lowercase();
        let filtered_indices: Vec<usize> = diff
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                needle.is_empty() || e.relative_path.to_ascii_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();

        let max_abs_delta = diff
            .entries
            .iter()
            .map(|e| e.delta_for(metric).unsigned_abs())
            .max()
            .unwrap_or(1)
            .max(1);

        let row_height = 22.0_f32;
        egui::ScrollArea::vertical()
            .id_salt("diff_results_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_height, filtered_indices.len(), |ui, row_range| {
                for row_idx in row_range {
                    let entry = &diff.entries[filtered_indices[row_idx]];
                    let delta = entry.delta_for(metric);
                    let before_v = entry.before_for(metric);
                    let after_v = entry.after_for(metric);

                    let (status_color, badge) = match entry.status {
                        DiffStatus::Added => (palette.danger, "+ Eklendi".to_string()),
                        DiffStatus::Grown => {
                            (palette.danger, format!("{} Büyüdü", icons::SORT_ASC))
                        }
                        DiffStatus::Removed => (palette.success, "- Silindi".to_string()),
                        DiffStatus::Shrunk => {
                            (palette.success, format!("{} Küçüldü", icons::SORT_DESC))
                        }
                        DiffStatus::Unchanged => (palette.text_muted, "Aynı".to_string()),
                    };

                    let bg = if row_idx % 2 == 1 {
                        palette.row_alt
                    } else {
                        Color32::TRANSPARENT
                    };

                    egui::Frame::NONE
                        .fill(bg)
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.set_min_height(row_height - 4.0);
                                let icon = if entry.is_dir {
                                    icons::FOLDER
                                } else {
                                    icons::FILE
                                };
                                ui.add_sized(
                                    [86.0, 18.0],
                                    egui::Label::new(
                                        RichText::new(badge).size(11.0).color(status_color),
                                    ),
                                );
                                ui.add_sized(
                                    [104.0, 18.0],
                                    egui::Label::new(
                                        RichText::new(format_signed_bytes(delta))
                                            .strong()
                                            .monospace()
                                            .size(12.0)
                                            .color(status_color),
                                    ),
                                );

                                // Mini visual delta bar
                                let (bar_rect, _) = ui.allocate_exact_size(
                                    Vec2::new(64.0, 10.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(bar_rect, 2.0, palette.bar_track);
                                let ratio =
                                    (delta.unsigned_abs() as f32 / max_abs_delta as f32)
                                        .clamp(0.03, 1.0);
                                let fill_rect = egui::Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(bar_rect.width() * ratio, bar_rect.height()),
                                );
                                ui.painter().rect_filled(fill_rect, 2.0, status_color);

                                ui.add_sized(
                                    [86.0, 18.0],
                                    egui::Label::new(
                                        RichText::new(format_bytes(before_v))
                                            .monospace()
                                            .size(11.0)
                                            .color(palette.text_muted),
                                    ),
                                );
                                ui.label(
                                    RichText::new(icons::ARROW_RIGHT)
                                        .size(11.0)
                                        .color(palette.text_muted),
                                );
                                ui.add_sized(
                                    [86.0, 18.0],
                                    egui::Label::new(
                                        RichText::new(format_bytes(after_v))
                                            .monospace()
                                            .size(11.0)
                                            .color(palette.text_secondary),
                                    ),
                                );
                                ui.label(
                                    RichText::new(format!("{icon} {}", entry.relative_path))
                                        .size(12.0)
                                        .color(palette.text_primary),
                                );
                            });
                        });
                }
            });
    };

    ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            egui::Window::new("Snapshot Karşılaştırma (Diff)")
                .open(&mut is_open)
                .resizable(true)
                .collapsible(false)
                .default_size([920.0, 600.0])
                .min_size([680.0, 420.0])
                .show(ui.ctx(), |ui| render_contents(ui));
        } else {
            if ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape)) {
                is_open = false;
            }
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(palette.bg_surface)
                        .inner_margin(Margin::same(10)),
                )
                .show(ui, |ui| render_contents(ui));
        }
    });

    // Run blocking native OS file dialogs cleanly outside the secondary viewport pass.
    if let Some(dlg) = pending_dialog {
        match dlg {
            PendingDiffDialog::PickBefore => {
                if let Some(path) = pick_dmap_file("Önceki Snapshot (.dmap) Seç") {
                    match load_snapshot(&path) {
                        Ok(loaded) => {
                            state.before_label = path.display().to_string();
                            state.before_snapshot = Some(loaded);
                            state.error = None;
                            state.recompute(live_arena, metric);
                        }
                        Err(err) => {
                            state.error = Some(format!("Önceki snapshot açılamadı: {err}"));
                        }
                    }
                }
            }
            PendingDiffDialog::PickAfter => {
                if let Some(path) = pick_dmap_file("Sonraki Snapshot (.dmap) Seç") {
                    match load_snapshot(&path) {
                        Ok(loaded) => {
                            state.after_label = path.display().to_string();
                            state.after_snapshot = Some(loaded);
                            state.use_live_as_after = false;
                            state.error = None;
                            state.recompute(live_arena, metric);
                        }
                        Err(err) => {
                            state.error = Some(format!("Sonraki snapshot açılamadı: {err}"));
                        }
                    }
                }
            }
            PendingDiffDialog::ExportCsv => {
                if let Some(diff) = state.diff.as_ref()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_title("Diff Raporunu CSV Olarak Kaydet")
                        .set_file_name("dmap-diff.csv")
                        .add_filter("CSV", &["csv"])
                        .save_file()
                {
                    match std::fs::File::create(&path)
                        .map_err(|e| dmap_core::DmapError::io(&path, e))
                        .and_then(|f| export_diff_csv(diff, std::io::BufWriter::new(f)))
                    {
                        Ok(n) => {
                            state.export_notice = Some(format!(
                                "{} satır CSV kaydedildi: {}",
                                format_count(n as u64),
                                path.display()
                            ));
                        }
                        Err(e) => state.error = Some(format!("CSV dışa aktarma hatası: {e}")),
                    }
                }
            }
            PendingDiffDialog::ExportJson => {
                if let Some(diff) = state.diff.as_ref()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_title("Diff Raporunu JSON Olarak Kaydet")
                        .set_file_name("dmap-diff.json")
                        .add_filter("JSON", &["json"])
                        .save_file()
                {
                    match std::fs::File::create(&path)
                        .map_err(|e| dmap_core::DmapError::io(&path, e))
                        .and_then(|f| export_diff_json(diff, std::io::BufWriter::new(f)))
                    {
                        Ok(()) => {
                            state.export_notice =
                                Some(format!("JSON kaydedildi: {}", path.display()));
                        }
                        Err(e) => state.error = Some(format!("JSON dışa aktarma hatası: {e}")),
                    }
                }
            }
        }
    }

    state.open = is_open;
}

fn pick_dmap_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter("dmap Snapshot", &["dmap"])
        .pick_file()
}
