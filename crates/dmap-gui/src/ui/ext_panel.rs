//! Top-right panel: virtualized Extension Breakdown statistics table with color swatches,
//! categories/descriptions, dynamic sorting, quick filtering, and Treemap highlight selection.

use dmap_core::{ExtId, ExtStat, SizeMetric, TreeArena, contains_ascii_case_insensitive};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::colors::{ThemePalette, extension_category, extension_color};
use crate::format::{format_bytes, format_count, format_percentage};
use crate::icons;

const ROW_HEIGHT: f32 = 24.0;
const HEADER_HEIGHT: f32 = 24.0;

/// Sortable columns inside the Extension Breakdown panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExtSortColumn {
    #[default]
    Size,
    Extension,
    Category,
    FileCount,
}

/// Persistent UI state for the Extension Breakdown panel.
#[derive(Debug, Clone)]
pub struct ExtPanelState {
    pub sort_col: ExtSortColumn,
    pub sort_desc: bool,
    pub filter_text: String,
}

impl Default for ExtPanelState {
    fn default() -> Self {
        Self {
            sort_col: ExtSortColumn::Size,
            sort_desc: true,
            filter_text: String::new(),
        }
    }
}

/// Optional cross-panel actions emitted by [`show_ext_panel`].
#[derive(Debug, Default)]
pub struct ExtPanelActions {
    /// Requests filtering the Search Results view by this extension.
    pub filter_in_search: Option<ExtId>,
}

/// Renders the virtualized Extension Breakdown table inside the right side panel.
#[allow(clippy::too_many_arguments)]
pub fn show_ext_panel(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: Option<&TreeArena>,
    ext_stats: &[ExtStat],
    size_metric: SizeMetric,
    selected_ext: &mut Option<ExtId>,
    state: &mut ExtPanelState,
) -> ExtPanelActions {
    let mut actions = ExtPanelActions::default();

    // Header bar (exact 28px height matching the left-hand tab strip so borders align seamlessly)
    const HEADER_BAR_H: f32 = 28.0;
    egui::Frame::NONE
        .fill(palette.bg_elevated)
        .inner_margin(Margin::symmetric(8, 5))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = HEADER_BAR_H;
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), HEADER_BAR_H),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_height(HEADER_BAR_H);
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.label(icons::tinted(icons::EXTENSIONS, 14.0, palette.accent));
                    ui.label(
                        RichText::new("Uzantılar")
                            .strong()
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                    if !ext_stats.is_empty() {
                        ui.label(
                            RichText::new(format!("({})", format_count(ext_stats.len() as u64)))
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.set_height(HEADER_BAR_H);
                        if !ext_stats.is_empty() {
                            if !state.filter_text.is_empty()
                                && ui
                                    .add(
                                        egui::Button::new(icons::regular(icons::CLOSE, 12.0))
                                            .frame(false)
                                            .min_size(Vec2::new(22.0, 24.0)),
                                    )
                                    .on_hover_text("Uzantı filtresini temizle")
                                    .clicked()
                            {
                                state.filter_text.clear();
                            }
                            let filter_w = (ui.available_width() - 6.0).clamp(72.0, 118.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut state.filter_text)
                                    .hint_text("Uzantı/kategori...")
                                    .align(Align2::LEFT_CENTER)
                                    .min_size(Vec2::new(filter_w, 24.0))
                                    .desired_width(filter_w),
                            );
                        }
                    });
                },
            );
        });

    let Some(arena) = arena else {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Tarama sonrası uzantı dağılımı\nburada listelenir.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
        });
        return actions;
    };

    if ext_stats.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Dosya bulunamadı.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
        });
        return actions;
    }

    let total_bytes: u64 = match size_metric {
        SizeMetric::Allocated => arena[arena.root()].allocated_size,
        SizeMetric::Logical => arena[arena.root()].logical_size,
    };

    // Active Treemap highlight summary banner when an extension is selected
    if let Some(sel_id) = *selected_ext
        && let Some(stat) = ext_stats.iter().find(|s| s.ext_id == sel_id)
    {
        let ext_str = arena.extensions().resolve(sel_id);
        let display_ext = format_ext_label(sel_id, ext_str);
        let swatch = extension_color(ext_str);
        let sz = match size_metric {
            SizeMetric::Allocated => stat.allocated_size,
            SizeMetric::Logical => stat.logical_size,
        };
        let pct = if total_bytes > 0 {
            (sz as f64 / total_bytes as f64) * 100.0
        } else {
            stat.percentage
        };

        egui::Frame::NONE
            .fill(palette.row_selected)
            .inner_margin(Margin::symmetric(8, 5))
            .stroke(Stroke::new(1.0_f32, palette.accent.linear_multiply(0.5)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (sw_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter().rect_filled(sw_rect, CornerRadius::same(2), swatch);
                    ui.label(
                        RichText::new(format!(
                            "{display_ext} · {} ({})",
                            format_bytes(sz),
                            format_percentage(pct)
                        ))
                        .strong()
                        .size(11.5)
                        .color(palette.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(icons::CLOSE)
                            .on_hover_text("Treemap vurgusunu kaldır")
                            .clicked()
                        {
                            *selected_ext = None;
                        }
                        if ui
                            .small_button(format!("{} Dosyalar", icons::SEARCH))
                            .on_hover_text("Bu uzantıdaki tüm dosyaları Arama Sonuçları'nda listele")
                            .clicked()
                        {
                            actions.filter_in_search = Some(sel_id);
                        }
                    });
                });
            });
    }

    // Build filtered + sorted view indices (ext_stats typically has 50-2,000 entries, so this is < 50 us).
    let filter_needle = state.filter_text.trim().to_ascii_lowercase();
    let mut view_indices: Vec<usize> = if filter_needle.is_empty() {
        (0..ext_stats.len()).collect()
    } else {
        ext_stats
            .iter()
            .enumerate()
            .filter_map(|(i, stat)| {
                let ext_str = arena.extensions().resolve(stat.ext_id);
                let label = format_ext_label(stat.ext_id, ext_str);
                let cat = extension_category(ext_str);
                if contains_ascii_case_insensitive(&label, &filter_needle)
                    || cat.to_lowercase().contains(&filter_needle)
                {
                    Some(i)
                } else {
                    None
                }
            })
            .collect()
    };

    if state.sort_col != ExtSortColumn::Size || !state.sort_desc {
        let sort_col = state.sort_col;
        let sort_desc = state.sort_desc;
        view_indices.sort_unstable_by(|&ia, &ib| {
            let a = &ext_stats[ia];
            let b = &ext_stats[ib];
            let size_a = match size_metric {
                SizeMetric::Allocated => a.allocated_size,
                SizeMetric::Logical => a.logical_size,
            };
            let size_b = match size_metric {
                SizeMetric::Allocated => b.allocated_size,
                SizeMetric::Logical => b.logical_size,
            };
            let ord = match sort_col {
                ExtSortColumn::Size => size_a.cmp(&size_b).then_with(|| a.file_count.cmp(&b.file_count)),
                ExtSortColumn::FileCount => a.file_count.cmp(&b.file_count).then_with(|| size_a.cmp(&size_b)),
                ExtSortColumn::Extension => {
                    let ea = arena.extensions().resolve(a.ext_id).unwrap_or("");
                    let eb = arena.extensions().resolve(b.ext_id).unwrap_or("");
                    ea.cmp(eb)
                }
                ExtSortColumn::Category => {
                    let ca = extension_category(arena.extensions().resolve(a.ext_id));
                    let cb = extension_category(arena.extensions().resolve(b.ext_id));
                    ca.cmp(cb).then_with(|| size_b.cmp(&size_a))
                }
            };
            let directed = if sort_desc { ord.reverse() } else { ord };
            directed.then_with(|| a.ext_id.cmp(&b.ext_id))
        });
    }

    // Column header row (clickable to sort)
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
        let cols = ExtColumns::compute(header_rect);
        let font = FontId::proportional(11.0);

        let headers = [
            (cols.ext, "Uzantı", ExtSortColumn::Extension, Align2::LEFT_CENTER),
            (cols.category, "Kategori", ExtSortColumn::Category, Align2::LEFT_CENTER),
            (cols.pct, "%", ExtSortColumn::Size, Align2::RIGHT_CENTER),
            (cols.size, "Boyut", ExtSortColumn::Size, Align2::RIGHT_CENTER),
            (cols.files, "Dosya", ExtSortColumn::FileCount, Align2::RIGHT_CENTER),
        ];

        for (i, (rect, label, col_kind, align)) in headers.into_iter().enumerate() {
            if rect.width() < 12.0 {
                continue;
            }
            let resp = ui.interact(rect, ui.scope_id().with(("ext_hdr", i)), Sense::click());
            if resp.hovered() {
                painter.rect_filled(rect, 0.0, palette.row_hover);
            }
            if resp.clicked() {
                if state.sort_col == col_kind {
                    state.sort_desc = !state.sort_desc;
                } else {
                    state.sort_col = col_kind;
                    state.sort_desc = matches!(col_kind, ExtSortColumn::Size | ExtSortColumn::FileCount);
                }
            }

            let is_active = state.sort_col == col_kind && i != 2; // Arrow on Boyut rather than duplicating on %
            let text = if is_active {
                let arrow = if state.sort_desc {
                    icons::SORT_DESC
                } else {
                    icons::SORT_ASC
                };
                format!("{label} {arrow}")
            } else {
                label.to_string()
            };
            let color = if is_active || (i == 2 && state.sort_col == ExtSortColumn::Size) {
                palette.accent
            } else {
                palette.text_secondary
            };

            let pos = match align {
                Align2::LEFT_CENTER => Pos2::new(rect.left() + 6.0, header_rect.center().y),
                _ => Pos2::new(rect.right() - 5.0, header_rect.center().y),
            };
            painter
                .with_clip_rect(rect)
                .text(pos, align, text, font.clone(), color);
        }
    }

    if view_indices.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Filtreye uyan uzantı yok.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
        });
        return actions;
    }

    // Virtualized row list
    egui::ScrollArea::vertical()
        .id_salt("ext_breakdown_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, view_indices.len(), |ui, row_range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row_idx in row_range {
                let stat = ext_stats[view_indices[row_idx]];
                let ext_str = arena.extensions().resolve(stat.ext_id);
                let display_ext = format_ext_label(stat.ext_id, ext_str);
                let category = extension_category(ext_str);
                let swatch = extension_color(ext_str);
                let size_val = match size_metric {
                    SizeMetric::Allocated => stat.allocated_size,
                    SizeMetric::Logical => stat.logical_size,
                };
                let pct = if total_bytes > 0 {
                    (size_val as f64 / total_bytes as f64) * 100.0
                } else {
                    stat.percentage
                };

                let is_selected = *selected_ext == Some(stat.ext_id);
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::click(),
                );
                if resp.clicked() {
                    if is_selected {
                        *selected_ext = None;
                    } else {
                        *selected_ext = Some(stat.ext_id);
                    }
                }
                if resp.double_clicked() {
                    *selected_ext = Some(stat.ext_id);
                    actions.filter_in_search = Some(stat.ext_id);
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

                let cols = ExtColumns::compute(rect);
                let cy = rect.center().y;

                // Color swatch square
                let swatch_rect = Rect::from_center_size(
                    Pos2::new(cols.ext.left() + 10.0, cy),
                    Vec2::new(10.0, 10.0),
                );
                painter.rect_filled(swatch_rect, CornerRadius::same(2), swatch);
                painter.rect_stroke(
                    swatch_rect,
                    CornerRadius::same(2),
                    Stroke::new(0.8_f32, Color32::from_black_alpha(90)),
                    egui::StrokeKind::Inside,
                );

                // Extension label (clipped to column)
                let ext_clip = Rect::from_min_max(
                    Pos2::new(swatch_rect.right() + 6.0, rect.top()),
                    Pos2::new(cols.ext.right() - 2.0, rect.bottom()),
                );
                painter.with_clip_rect(ext_clip).text(
                    Pos2::new(ext_clip.left(), cy),
                    Align2::LEFT_CENTER,
                    &display_ext,
                    FontId::proportional(12.0),
                    palette.text_primary,
                );

                // Category / Description column (visible whenever panel width allows)
                if cols.category.width() >= 20.0 {
                    let cat_clip = Rect::from_min_max(
                        Pos2::new(cols.category.left() + 4.0, rect.top()),
                        Pos2::new(cols.category.right() - 2.0, rect.bottom()),
                    );
                    painter.with_clip_rect(cat_clip).text(
                        Pos2::new(cat_clip.left(), cy),
                        Align2::LEFT_CENTER,
                        category,
                        FontId::proportional(11.0),
                        palette.text_muted,
                    );
                }

                // Mini inline bar + percentage
                let bar_rect = Rect::from_min_max(
                    Pos2::new(cols.pct.left() + 2.0, rect.bottom() - 4.5),
                    Pos2::new(cols.pct.right() - 4.0, rect.bottom() - 2.0),
                );
                painter.rect_filled(bar_rect, CornerRadius::same(1), palette.bar_track);
                let fill_w = (bar_rect.width() * (pct as f32 / 100.0).clamp(0.0, 1.0))
                    .max(if pct > 0.0 { 1.5 } else { 0.0 });
                let fill_rect = Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, bar_rect.height()));
                painter.rect_filled(fill_rect, CornerRadius::same(1), swatch);

                painter.text(
                    Pos2::new(cols.pct.right() - 4.0, cy - 1.5),
                    Align2::RIGHT_CENTER,
                    format_percentage(pct),
                    FontId::monospace(10.5),
                    palette.text_secondary,
                );

                // Size
                painter.text(
                    Pos2::new(cols.size.right() - 4.0, cy),
                    Align2::RIGHT_CENTER,
                    format_bytes(size_val),
                    FontId::monospace(11.0),
                    palette.text_primary,
                );

                // File count
                painter.text(
                    Pos2::new(cols.files.right() - 5.0, cy),
                    Align2::RIGHT_CENTER,
                    format_count(stat.file_count),
                    FontId::monospace(10.5),
                    palette.text_secondary,
                );

                resp.on_hover_ui(|ui| {
                    ui.label(RichText::new(format!("{display_ext} — {category}")).strong());
                    ui.label(format!("Diskteki: {}", format_bytes(stat.allocated_size)));
                    ui.label(format!("Mantıksal: {}", format_bytes(stat.logical_size)));
                    ui.label(format!("Pay: {}", format_percentage(pct)));
                    ui.label(format!("Dosya sayısı: {}", format_count(stat.file_count)));
                    ui.separator();
                    ui.label(
                        RichText::new("Tıkla: Treemap'te vurgula · Çift tıkla: Dosyaları listele")
                            .size(10.5)
                            .color(palette.text_muted),
                    );
                });
            }
        });

    actions
}

/// Formats an interned extension ID for human display (`.mp4`, `[Uzantısız]`, `[Diğer]`).
pub fn format_ext_label(ext_id: ExtId, resolved: Option<&str>) -> String {
    match (ext_id, resolved) {
        (ExtId::NONE, _) => "[Uzantısız]".to_string(),
        (ExtId::OTHER, _) => "[Diğer]".to_string(),
        (_, Some(s)) => format!(".{s}"),
        (_, None) => "[Uzantısız]".to_string(),
    }
}

struct ExtColumns {
    ext: Rect,
    category: Rect,
    pct: Rect,
    size: Rect,
    files: Rect,
}

impl ExtColumns {
    fn compute(row: Rect) -> Self {
        let total = row.width().max(220.0);
        let files_w = 50.0_f32.min(total * 0.16);
        let size_w = 74.0_f32.min(total * 0.24);
        let pct_w = 48.0_f32.min(total * 0.15);
        let rem = (total - files_w - size_w - pct_w).max(80.0);

        // Allocate a dedicated Category column whenever the panel is >= 275 px wide.
        let (ext_w, cat_w) = if total >= 275.0 {
            let cw = (rem * 0.44).clamp(54.0, 120.0);
            ((rem - cw).max(64.0), cw)
        } else {
            (rem, 0.0)
        };

        let x0 = row.left();
        let x1 = x0 + ext_w;
        let x2 = x1 + cat_w;
        let x3 = x2 + pct_w;
        let x4 = x3 + size_w;
        let x5 = row.right();

        Self {
            ext: Rect::from_min_max(Pos2::new(x0, row.top()), Pos2::new(x1, row.bottom())),
            category: Rect::from_min_max(Pos2::new(x1, row.top()), Pos2::new(x2, row.bottom())),
            pct: Rect::from_min_max(Pos2::new(x2, row.top()), Pos2::new(x3, row.bottom())),
            size: Rect::from_min_max(Pos2::new(x3, row.top()), Pos2::new(x4, row.bottom())),
            files: Rect::from_min_max(Pos2::new(x4, row.top()), Pos2::new(x5, row.bottom())),
        }
    }
}
