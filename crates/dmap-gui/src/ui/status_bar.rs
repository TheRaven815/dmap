//! Bottom status bar showing live scan progress or selected-path & volume summary.

use std::path::Path;

use dmap_core::{NodeId, SizeMetric, TreeArena};
use dmap_scanner::{ProgressEstimate, ScanPhase, ScanProgress, ScanSummary};
use eframe::egui::{self, Align, Color32, Margin, RichText, Stroke, Vec2};

use crate::colors::ThemePalette;
use crate::format::{format_bytes, format_count, format_duration};
use crate::icons;

/// Interactive actions emitted by the bottom status bar.
#[derive(Debug, Default)]
pub struct StatusBarActions {
    pub open_error_report: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn show_status_bar(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    scanning_target: Option<&Path>,
    progress: Option<&ScanProgress>,
    subtree_rescan_target: Option<&Path>,
    status_notice: Option<(&str, bool)>,
    arena: Option<&TreeArena>,
    summary: Option<&ScanSummary>,
    selected: Option<NodeId>,
    hovered: Option<NodeId>,
    size_metric: SizeMetric,
    last_error: Option<&str>,
) -> StatusBarActions {
    let mut actions = StatusBarActions::default();

    const STATUS_H: f32 = 22.0;
    egui::Panel::bottom("dmap_status_bar")
        .frame(
            egui::Frame::NONE
                .fill(palette.bg_surface)
                .inner_margin(Margin::symmetric(10, 5))
                .stroke(Stroke::new(1.0_f32, palette.border_subtle)),
        )
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = STATUS_H;
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), STATUS_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(STATUS_H);
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);

                    if let Some(target) = scanning_target {
                        show_scanning_status(ui, palette, target, progress);
                    } else if let Some(sub_target) = subtree_rescan_target {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!(
                                "Alt ağaç yeniden taranıyor: {} ...",
                                sub_target.display()
                            ))
                            .strong()
                            .size(12.0)
                            .color(palette.accent),
                        );
                    } else if let Some(err) = last_error {
                        ui.label(icons::tinted_fill(icons::WARNING, 13.0, palette.danger));
                        ui.label(RichText::new(err).size(12.0).color(palette.danger));
                    } else if let (Some(arena), Some(summary)) = (arena, summary) {
                        show_completed_status(
                            ui,
                            palette,
                            arena,
                            summary,
                            selected,
                            hovered,
                            size_metric,
                            status_notice,
                            &mut actions,
                        );
                    } else if let Some((msg, is_err)) = status_notice {
                        let color = if is_err {
                            palette.danger
                        } else {
                            palette.success
                        };
                        ui.label(RichText::new(msg).size(12.0).strong().color(color));
                    } else {
                        ui.label(
                            RichText::new("Hazır — Taramak için bir sürücü veya klasör seçip 'Tara' düğmesine basın.")
                                .size(12.0)
                                .color(palette.text_secondary),
                        );
                    }
                },
            );
        });

    actions
}

fn show_scanning_status(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    target: &Path,
    progress: Option<&ScanProgress>,
) {
    let Some(p) = progress else {
        ui.spinner();
        ui.label(
            RichText::new(format!("Tarama başlatılıyor: {} ...", target.display()))
                .size(12.0)
                .color(palette.text_primary),
        );
        return;
    };

    let phase_text = match p.phase {
        ScanPhase::Initializing => "Hazırlanıyor",
        ScanPhase::ReadingMft => "NTFS $MFT Okunuyor",
        ScanPhase::BuildingTree => "Dizin Ağacı Kuruluyor",
        ScanPhase::WalkingFilesystem => "Dosya Sistemi Taranıyor",
        ScanPhase::Aggregating => "Boyutlar Hesaplanıyor",
        ScanPhase::Completed => "Tamamlandı",
        ScanPhase::Cancelled => "İptal Ediliyor",
    };

    // Exact bar for MFT, estimated bar (bytes / volume used) for root walks, pulse otherwise.
    let bar = match p.estimate() {
        ProgressEstimate::Exact(frac) => egui::ProgressBar::new(frac)
            .desired_width(180.0)
            .desired_height(15.0)
            .text(format!("{:.0}%", frac * 100.0)),
        ProgressEstimate::Approximate(frac) => egui::ProgressBar::new(frac)
            .desired_width(180.0)
            .desired_height(15.0)
            .text(format!("~{:.0}%", frac * 100.0)),
        ProgressEstimate::Unknown => {
            let pulse = ((p.elapsed.as_secs_f32() * 0.45) % 1.0).clamp(0.05, 0.95);
            egui::ProgressBar::new(pulse)
                .desired_width(180.0)
                .desired_height(15.0)
                .animate(true)
        }
    };
    let bar_resp = ui.add(bar);
    if matches!(p.estimate(), ProgressEstimate::Approximate(_)) {
        bar_resp.on_hover_text(
            "Tahmini ilerleme: taranan boyut / sürücüdeki dolu alan. \
             Erişilemeyen klasörler ve sistem verisi nedeniyle %100'e ulaşmayabilir.",
        );
    }

    ui.label(
        RichText::new(format!("{phase_text} ({})", target.display()))
            .strong()
            .size(12.0)
            .color(palette.accent),
    );
    ui.separator();

    ui.label(
        RichText::new(format!(
            "{} dosya · {} klasör · {}",
            format_count(p.files_scanned),
            format_count(p.dirs_scanned),
            format_bytes(p.bytes_scanned),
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
        if p.access_denied_count > 0 {
            ui.separator();
            ui.label(
                RichText::new(format!("Erişim yok: {}", format_count(p.access_denied_count)))
                    .size(11.5)
                    .color(palette.warning_text),
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn show_completed_status(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    summary: &ScanSummary,
    selected: Option<NodeId>,
    hovered: Option<NodeId>,
    size_metric: SizeMetric,
    status_notice: Option<(&str, bool)>,
    actions: &mut StatusBarActions,
) {
    // Right side: concise scan metrics
    let total_size = match size_metric {
        SizeMetric::Allocated => summary.total_allocated_bytes,
        SizeMetric::Logical => summary.total_logical_bytes,
    };
    let mem = arena.memory_stats();

    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        ui.label(
            RichText::new(format!("RAM: {}", format_bytes(mem.total_bytes as u64)))
                .monospace()
                .size(11.0)
                .color(palette.text_muted),
        );
        ui.separator();

        ui.label(
            RichText::new(format!(
                "{} · {}",
                summary.engine_used,
                format_duration(summary.elapsed)
            ))
            .size(11.5)
            .color(palette.text_secondary),
        );

        if summary.access_denied_count > 0 {
            ui.separator();
            let err_btn = egui::Button::new((
                icons::tinted_fill(icons::WARNING, 12.5, palette.warning_text),
                RichText::new(format!(
                    "{} erişim reddedildi",
                    format_count(summary.access_denied_count)
                ))
                .size(11.5)
                .color(palette.warning_text),
            ))
            .fill(palette.warning_bg)
            .stroke(Stroke::new(0.8_f32, palette.warning_border))
            .min_size(Vec2::new(0.0, 20.0));
            if ui
                .add(err_btn)
                .on_hover_text("Erişim reddedilen klasör ve tarama hatalarını görüntüle")
                .clicked()
            {
                actions.open_error_report = true;
            }
        }

        ui.separator();
        ui.label(
            RichText::new(format!(
                "Toplam: {} ({} dosya, {} klasör)",
                format_bytes(total_size),
                format_count(summary.total_files),
                format_count(summary.total_dirs),
            ))
            .size(11.5)
            .color(palette.text_primary),
        );

        // Left-aligned remaining space: transient action notice, hovered treemap node, or selected path
        ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
            if let Some((msg, is_err)) = status_notice
                && hovered.is_none()
            {
                let color = if is_err {
                    palette.danger
                } else {
                    palette.success
                };
                ui.add(
                    egui::Label::new(RichText::new(msg).size(11.5).strong().color(color))
                        .truncate(),
                );
                return;
            }
            let active_node = hovered.or(selected);
            let path_text = match active_node {
                Some(id) if id.is_some() && id.index() < arena.len() => {
                    let node = &arena[id];
                    let sz = size_metric.node_size(node);
                    if hovered.is_some() {
                        format!("{}  [{}]", arena.full_path_string(id), format_bytes(sz))
                    } else {
                        arena.full_path_string(id)
                    }
                }
                _ => summary.target.to_string_lossy().into_owned(),
            };
            let text_color = if hovered.is_some() {
                palette.accent
            } else {
                Color32::from_rgb(
                    palette.text_secondary.r(),
                    palette.text_secondary.g(),
                    palette.text_secondary.b(),
                )
            };
            ui.add(
                egui::Label::new(
                    RichText::new(path_text)
                        .monospace()
                        .size(11.5)
                        .color(text_color),
                )
                .truncate(),
            );
        });
    });
}
