//! Transparent Access Denied and scan error reporting modal window.

use dmap_core::{MftEligibility, contains_ascii_case_insensitive};
use dmap_scanner::ScanSummary;
use eframe::egui::{
    self, Align, Align2, FontId, Key, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::colors::ThemePalette;
use crate::format::format_count;
use crate::icon::shared_window_icon;
use crate::icons;

const ROW_HEIGHT: f32 = 23.0;

/// Actions emitted by the Access Denied / Error Report modal window.
#[derive(Debug, Default)]
pub struct ErrorReportActions {
    pub relaunch_elevated: bool,
}

/// Renders the Access Denied & scan errors inspection window when `*open` is `true`.
#[allow(clippy::too_many_arguments)]
pub fn show_error_report_window(
    ctx: &egui::Context,
    palette: ThemePalette,
    summary: Option<&ScanSummary>,
    is_elevated: bool,
    open: &mut bool,
    filter_text: &mut String,
) -> ErrorReportActions {
    let mut actions = ErrorReportActions::default();
    if !*open {
        return actions;
    }

    let mut window_open = *open;
    let viewport_id = egui::ViewportId::from_hash_of("dmap_error_report_viewport");
    let builder = egui::ViewportBuilder::default()
        .with_title("Erişim Reddedildi ve Tarama Hataları — dmap")
        .with_icon(shared_window_icon())
        .with_inner_size([780.0, 480.0])
        .with_min_inner_size([480.0, 280.0])
        .with_resizable(true);

    let mut render_contents = |ui: &mut egui::Ui| {
        let Some(summary) = summary else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Henüz tamamlanmış bir tarama bulunmuyor.")
                        .color(palette.text_muted),
                );
            });
            return;
        };

        // Summary banner
        egui::Frame::NONE
            .fill(palette.bg_elevated)
            .inner_margin(Margin::symmetric(10, 7))
            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
            .show(ui, |ui| {
                let count = summary.access_denied_count;
                ui.horizontal(|ui| {
                    if count == 0 {
                        ui.label(
                            RichText::new(format!(
                                "{} Bu taramada erişim hatası oluşmadı.",
                                icons::CHECK
                            ))
                            .strong()
                            .size(13.0)
                            .color(palette.success),
                        );
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "{} Toplam {} erişim reddedildi / okuma hatası",
                                icons::WARNING,
                                format_count(count)
                            ))
                            .strong()
                            .size(13.0)
                            .color(palette.warning_text),
                        );
                        if (summary.access_denied_paths.len() as u64) < count {
                            ui.label(
                                RichText::new(format!(
                                    "(ilk {} kayıt gösteriliyor)",
                                    format_count(summary.access_denied_paths.len() as u64)
                                ))
                                .size(12.0)
                                .color(palette.text_muted),
                            );
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if !summary.access_denied_paths.is_empty()
                            && ui
                                .small_button(format!("{} Listeyi Kopyala", icons::COPY))
                                .on_hover_text("Tüm hatalı yolları panoya kopyala")
                                .clicked()
                        {
                            let mut buf = String::new();
                            for entry in &summary.access_denied_paths {
                                buf.push_str(&entry.path.to_string_lossy());
                                buf.push('\t');
                                buf.push_str(&entry.reason);
                                buf.push('\n');
                            }
                            ui.ctx().copy_text(buf);
                        }
                    });
                });

                // Hint for unprivileged NTFS scans
                let can_elevate_ntfs = !is_elevated
                    && summary
                        .volume
                        .as_ref()
                        .is_some_and(|v| v.mft_eligibility == MftEligibility::RequiresElevation);
                if count > 0 && can_elevate_ntfs {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(
                                "İpucu: NTFS sürücülerde Yönetici olarak $MFT taraması yapmak sistem klasörlerini de erişim hatası olmadan okur.",
                            )
                            .size(12.0)
                            .color(palette.text_secondary),
                        );
                        if ui
                            .small_button(format!("{} Yönetici Olarak Yeniden Başlat", icons::SHIELD))
                            .clicked()
                        {
                            actions.relaunch_elevated = true;
                        }
                    });
                }
            });

        if summary.access_denied_paths.is_empty() {
            ui.add_space(16.0);
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Listelenecek hata kaydı yok.")
                        .size(13.0)
                        .color(palette.text_muted),
                );
            });
            return;
        }

        // Filter bar inside modal
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Filtrele:")
                    .size(12.0)
                    .color(palette.text_secondary),
            );
            ui.add(
                egui::TextEdit::singleline(filter_text)
                    .hint_text("Klasör yolu veya hata nedeni...")
                    .desired_width(280.0),
            );
            if !filter_text.is_empty() && ui.small_button(icons::CLOSE).clicked() {
                filter_text.clear();
            }
        });
        ui.add_space(4.0);

        let needle = filter_text.trim().to_ascii_lowercase();
        let filtered_indices: Vec<usize> = if needle.is_empty() {
            (0..summary.access_denied_paths.len()).collect()
        } else {
            summary
                .access_denied_paths
                .iter()
                .enumerate()
                .filter_map(|(idx, e)| {
                    let p = e.path.to_string_lossy();
                    if contains_ascii_case_insensitive(&p, &needle)
                        || contains_ascii_case_insensitive(&e.reason, &needle)
                    {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect()
        };

        // Table Header
        let header_rect = ui.allocate_space(Vec2::new(ui.available_width(), 24.0)).1;
        {
            let painter = ui.painter();
            painter.rect_filled(header_rect, 0.0, palette.bg_canvas);
            painter.line_segment(
                [header_rect.left_bottom(), header_rect.right_bottom()],
                Stroke::new(1.0_f32, palette.border_subtle),
            );
            let cols = ErrorCols::compute(header_rect);
            let font = FontId::proportional(12.0);
            painter.text(
                Pos2::new(cols.idx.right() - 6.0, header_rect.center().y),
                Align2::RIGHT_CENTER,
                "#",
                font.clone(),
                palette.text_secondary,
            );
            painter.text(
                Pos2::new(cols.path.left() + 8.0, header_rect.center().y),
                Align2::LEFT_CENTER,
                "Yol",
                font.clone(),
                palette.text_secondary,
            );
            painter.text(
                Pos2::new(cols.reason.left() + 8.0, header_rect.center().y),
                Align2::LEFT_CENTER,
                "Hata / Neden",
                font,
                palette.text_secondary,
            );
        }

        if filtered_indices.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Filtreye uyan hata kaydı bulunamadı.")
                        .size(12.0)
                        .color(palette.text_muted),
                );
            });
            return;
        }

        // Virtualized error list
        egui::ScrollArea::vertical()
            .id_salt("dmap_error_report_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, filtered_indices.len(), |ui, row_range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row_pos in row_range {
                    let entry = &summary.access_denied_paths[filtered_indices[row_pos]];
                    let path_str = entry.path.to_string_lossy();
                    let (rect, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), ROW_HEIGHT),
                        Sense::click(),
                    );
                    if resp.clicked() {
                        ui.ctx().copy_text(path_str.to_string());
                    }
                    let bg = if resp.hovered() {
                        palette.row_hover
                    } else if row_pos % 2 == 1 {
                        palette.row_alt
                    } else {
                        palette.bg_surface
                    };
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 0.0, bg);

                    let cols = ErrorCols::compute(rect);
                    let cy = rect.center().y;

                    painter.text(
                        Pos2::new(cols.idx.right() - 6.0, cy),
                        Align2::RIGHT_CENTER,
                        format!("{}", row_pos + 1),
                        FontId::monospace(11.0),
                        palette.text_muted,
                    );

                    let path_clip = Rect::from_min_max(
                        Pos2::new(cols.path.left() + 8.0, rect.top()),
                        Pos2::new(cols.path.right() - 6.0, rect.bottom()),
                    );
                    painter.with_clip_rect(path_clip).text(
                        Pos2::new(path_clip.left(), cy),
                        Align2::LEFT_CENTER,
                        path_str.as_ref(),
                        FontId::monospace(11.0),
                        palette.text_primary,
                    );

                    let reason_clip = Rect::from_min_max(
                        Pos2::new(cols.reason.left() + 8.0, rect.top()),
                        Pos2::new(cols.reason.right() - 6.0, rect.bottom()),
                    );
                    painter.with_clip_rect(reason_clip).text(
                        Pos2::new(reason_clip.left(), cy),
                        Align2::LEFT_CENTER,
                        &entry.reason,
                        FontId::proportional(11.0),
                        palette.warning_text,
                    );

                    if resp.hovered() {
                        resp.on_hover_text(format!(
                            "{path_str}\n{}\n(Yolu kopyalamak için tıklayın)",
                            entry.reason
                        ));
                    }
                }
            });
    };

    ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            egui::Window::new("Erişim Reddedildi ve Tarama Hataları")
                .open(&mut window_open)
                .default_size([760.0, 440.0])
                .min_size([460.0, 260.0])
                .resizable(true)
                .collapsible(false)
                .show(ui.ctx(), |ui| render_contents(ui));
        } else {
            if ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape)) {
                window_open = false;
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
    *open = window_open;
    actions
}

struct ErrorCols {
    idx: Rect,
    path: Rect,
    reason: Rect,
}

impl ErrorCols {
    fn compute(row: Rect) -> Self {
        let total = row.width().max(400.0);
        let idx_w = 42.0;
        let reason_w = (total * 0.32).clamp(130.0, 260.0);
        let path_w = (total - idx_w - reason_w).max(160.0);

        let x0 = row.left();
        let x1 = x0 + idx_w;
        let x2 = x1 + path_w;
        let x3 = row.right();

        Self {
            idx: Rect::from_min_max(Pos2::new(x0, row.top()), Pos2::new(x1, row.bottom())),
            path: Rect::from_min_max(Pos2::new(x1, row.top()), Pos2::new(x2, row.bottom())),
            reason: Rect::from_min_max(Pos2::new(x2, row.top()), Pos2::new(x3, row.bottom())),
        }
    }
}
