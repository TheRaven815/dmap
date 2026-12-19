//! Shared right-click context menu and safe deletion / progress / error report modals.

use dmap_core::{NodeFlags, NodeId, TreeArena};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Margin, RichText, Stroke, Vec2,
};

use crate::colors::ThemePalette;
use crate::file_ops::{
    ActiveDeleteJob, DeleteBatchPlan, DeleteJobReport, DeleteMode, DeleteStage,
    classify_node_safety,
};
use crate::format::{format_bytes, format_count, format_duration};
use crate::icon::shared_window_icon;
use crate::icons;
use crate::ui::dialog::{
    DialogSpec, dialog_body, dialog_footer, primary_button, secondary_button, show_dialog,
};
use crate::ui::treemap_pane::zoomable_dir_for_selection;

/// Unified user command triggered from any right-click context menu or file-management shortcut.
#[derive(Debug, Clone)]
pub enum FileCommand {
    RevealInExplorer(NodeId),
    CopyPaths(Vec<NodeId>),
    OpenTerminal(NodeId),
    ShowProperties(NodeId),
    ZoomInto(NodeId),
    ZoomOut,
    RescanSubtree(NodeId),
    RequestDelete {
        targets: Vec<NodeId>,
        mode: DeleteMode,
    },
}

/// Renders the shared right-click context menu for a node (supporting multi-selection).
#[allow(clippy::too_many_arguments)]
pub fn show_node_context_menu(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    primary_node: NodeId,
    selected_nodes: &[NodeId],
    zoom_root: NodeId,
    can_zoom_out: bool,
    busy_modifying: bool,
    out_cmd: &mut Option<FileCommand>,
) {
    if primary_node.is_none() || primary_node.index() >= arena.len() {
        return;
    }

    let node = &arena[primary_node];
    let is_virtual = node.is_virtual();
    let is_deleted = node.flags.contains(NodeFlags::DELETED);
    let sel_count = selected_nodes.len().max(1);
    let multi = sel_count > 1;

    ui.set_min_width(265.0);
    ui.spacing_mut().interact_size.y = 24.0;
    ui.spacing_mut().button_padding = Vec2::new(6.0, 3.0);

    // Compact header showing target name (or multi-selection count)
    let header_text = if multi {
        format!("{sel_count} öğe seçili")
    } else {
        arena.name(primary_node).to_string()
    };
    ui.label(
        RichText::new(header_text)
            .strong()
            .size(12.0)
            .color(palette.text_secondary),
    );
    ui.separator();

    // 1. Reveal in File Explorer
    let reveal_btn = ui
        .add_enabled(
            !is_virtual && !is_deleted,
            egui::Button::new((
                icons::tinted(icons::FOLDER_OPEN, 14.0, palette.folder_icon),
                RichText::new("Dosya Gezgini'nde Göster").size(12.5),
            ))
            .frame(false),
        )
        .on_disabled_hover_text("Sanal alan düğümleri Dosya Gezgini'nde açılamaz.");
    if reveal_btn.clicked() {
        *out_cmd = Some(FileCommand::RevealInExplorer(primary_node));
        ui.close();
    }

    // 2. Copy Full Path(s)
    let copy_label = if multi {
        format!("{sel_count} Öğenin Tam Yolunu Kopyala  (Ctrl+C)")
    } else {
        "Tam Yolu Kopyala  (Ctrl+C)".to_string()
    };
    if ui
        .add(
            egui::Button::new((
                icons::tinted(icons::COPY, 14.0, palette.text_secondary),
                RichText::new(copy_label).size(12.5),
            ))
            .frame(false),
        )
        .clicked()
    {
        let targets = if selected_nodes.is_empty() {
            vec![primary_node]
        } else {
            selected_nodes.to_vec()
        };
        *out_cmd = Some(FileCommand::CopyPaths(targets));
        ui.close();
    }

    // 3. Open Terminal / PowerShell
    let term_label = if node.is_dir() {
        "Bu Dizinde Terminal / PowerShell Aç"
    } else {
        "Üst Klasörde Terminal / PowerShell Aç"
    };
    let term_btn = ui
        .add_enabled(
            !is_virtual && !is_deleted,
            egui::Button::new((
                icons::tinted(icons::TERMINAL, 14.0, palette.accent),
                RichText::new(term_label).size(12.5),
            ))
            .frame(false),
        )
        .on_disabled_hover_text("Sanal öğeler için terminal açılamaz.");
    if term_btn.clicked() {
        *out_cmd = Some(FileCommand::OpenTerminal(primary_node));
        ui.close();
    }

    // 4. Native OS Properties dialog
    let props_btn = ui
        .add_enabled(
            !is_virtual && !is_deleted,
            egui::Button::new((
                icons::tinted(icons::INFO, 14.0, palette.text_secondary),
                RichText::new("Özellikler (Properties)  (Alt+Enter)").size(12.5),
            ))
            .frame(false),
        )
        .on_disabled_hover_text("Sanal öğelerin işletim sistemi özellikleri yoktur.");
    if props_btn.clicked() {
        *out_cmd = Some(FileCommand::ShowProperties(primary_node));
        ui.close();
    }

    ui.separator();

    // 5. Zoom into folder on Treemap / Zoom out
    if let Some(zoom_target) = zoomable_dir_for_selection(Some(primary_node), zoom_root, arena)
        && !arena[zoom_target].is_virtual()
    {
        let zoom_label = if node.is_dir() {
            "Treemap'te Bu Klasöre Yakınlaştır"
        } else {
            "Treemap'te Üst Klasöre Yakınlaştır"
        };
        if ui
            .add(
                egui::Button::new((
                    icons::tinted(icons::ZOOM_IN, 14.0, palette.accent),
                    RichText::new(zoom_label).size(12.5),
                ))
                .frame(false),
            )
            .clicked()
        {
            *out_cmd = Some(FileCommand::ZoomInto(zoom_target));
            ui.close();
        }
    }
    if can_zoom_out
        && ui
            .add(
                egui::Button::new((
                    icons::tinted(icons::ARROW_UP, 14.0, palette.text_secondary),
                    RichText::new("Üst Dizine Çık  (Backspace)").size(12.5),
                ))
                .frame(false),
            )
            .clicked()
    {
        *out_cmd = Some(FileCommand::ZoomOut);
        ui.close();
    }

    // 6. Incremental Subtree Rescan
    let rescan_target = if !is_virtual && !is_deleted {
        if node.is_dir() {
            Some(primary_node)
        } else if node.parent.is_some() && !arena[node.parent].is_virtual() {
            Some(node.parent)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(dir_id) = rescan_target {
        let rescan_label = if dir_id == primary_node {
            "Bu Klasörü Yeniden Tara  (Ctrl+R)"
        } else {
            "Üst Klasörü Yeniden Tara  (Ctrl+R)"
        };
        let rescan_btn = ui
            .add_enabled(
                !busy_modifying,
                egui::Button::new((
                    icons::tinted(icons::REFRESH, 14.0, palette.accent),
                    RichText::new(rescan_label).size(12.5),
                ))
                .frame(false),
            )
            .on_disabled_hover_text("Devam eden bir tarama veya silme işlemi var.");
        if rescan_btn.clicked() {
            *out_cmd = Some(FileCommand::RescanSubtree(dir_id));
            ui.close();
        }
    }

    ui.separator();

    // 7. Safe Deletion: Recycle Bin (Delete) & Permanent Delete (Shift + Delete)
    let delete_targets: Vec<NodeId> = if selected_nodes.is_empty() {
        vec![primary_node]
    } else {
        selected_nodes.to_vec()
    };
    let all_blocked = delete_targets
        .iter()
        .all(|&id| classify_node_safety(arena, id).is_blocked());
    let blocked_tip = if all_blocked {
        classify_node_safety(arena, primary_node)
            .reason()
            .unwrap_or("Seçili öğeler güvenlik nedeniyle silinemez.")
            .to_string()
    } else if busy_modifying {
        "Devam eden bir dosya işlemi tamamlanana kadar bekleyin.".to_string()
    } else {
        String::new()
    };

    let recycle_label = if multi {
        format!("{sel_count} Öğeyi Geri Dönüşüm Kutusu'na Taşı  (Del)")
    } else {
        "Geri Dönüşüm Kutusu'na Taşı  (Del)".to_string()
    };
    let recycle_btn = ui
        .add_enabled(
            !all_blocked && !busy_modifying,
            egui::Button::new((
                icons::tinted(icons::TRASH, 14.0, palette.warning_text),
                RichText::new(recycle_label).size(12.5),
            ))
            .frame(false),
        )
        .on_disabled_hover_text(blocked_tip.clone());
    if recycle_btn.clicked() {
        *out_cmd = Some(FileCommand::RequestDelete {
            targets: delete_targets.clone(),
            mode: DeleteMode::RecycleBin,
        });
        ui.close();
    }

    let perm_label = if multi {
        format!("{sel_count} Öğeyi Kalıcı Olarak Sil...  (Shift+Del)")
    } else {
        "Kalıcı Olarak Sil...  (Shift+Del)".to_string()
    };
    let perm_enabled = !all_blocked && !busy_modifying;
    let perm_icon = if perm_enabled {
        icons::tinted_fill(icons::WARNING, 14.0, palette.danger)
    } else {
        icons::regular(icons::WARNING, 14.0)
    };
    let perm_text = if perm_enabled {
        RichText::new(perm_label).size(12.5).color(palette.danger)
    } else {
        RichText::new(perm_label).size(12.5)
    };
    let perm_btn = ui
        .add_enabled(
            perm_enabled,
            egui::Button::new((perm_icon, perm_text)).frame(false),
        )
        .on_disabled_hover_text(blocked_tip);
    if perm_btn.clicked() {
        *out_cmd = Some(FileCommand::RequestDelete {
            targets: delete_targets,
            mode: DeleteMode::Permanent,
        });
        ui.close();
    }
}

/// Interactive state for the pending delete confirmation modal.
#[derive(Debug, Clone)]
pub struct PendingDeleteConfirm {
    pub plan: DeleteBatchPlan,
    /// Mandatory checkbox when `plan.mode == DeleteMode::Permanent`.
    pub confirmed_permanent: bool,
    /// Mandatory checkbox when `plan.has_warnings` is true (e.g. inside `C:\Windows\...` or `SYSTEM`).
    pub confirmed_warning: bool,
}

impl PendingDeleteConfirm {
    pub fn new(plan: DeleteBatchPlan) -> Self {
        Self {
            plan,
            confirmed_permanent: false,
            confirmed_warning: false,
        }
    }
}

/// User decision returned by [`show_delete_confirm_modal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteConfirmOutcome {
    Pending,
    Cancelled,
    Confirmed,
}

/// Renders the safe deletion confirmation dialog (Recycle Bin & two-step Permanent Delete).
pub fn show_delete_confirm_modal(
    ctx: &egui::Context,
    palette: ThemePalette,
    state: &mut PendingDeleteConfirm,
) -> DeleteConfirmOutcome {
    let is_perm = state.plan.mode == DeleteMode::Permanent;
    let has_deletable = !state.plan.deletable.is_empty();
    let accent_col = if is_perm { palette.danger } else { palette.accent };

    let (title, icon, icon_color) = if !has_deletable {
        ("Silme Engellendi", icons::SHIELD, palette.warning_text)
    } else if is_perm {
        (state.plan.mode.title_tr(), icons::WARNING, palette.danger)
    } else {
        (state.plan.mode.title_tr(), icons::TRASH, palette.accent)
    };

    let spec = DialogSpec {
        id: "delete_confirm",
        title,
        icon,
        icon_color,
        width: 500.0,
        closable: true,
    };

    let resp = show_dialog(ctx, palette, &spec, |ui| {
        let mut outcome = DeleteConfirmOutcome::Pending;
        let plan = &state.plan;
        let count = plan.deletable.len();

        dialog_body(ui, |ui| {
            // Lead sentence
            let lead = if !has_deletable {
                "Seçilen öğeler kritik sistem koruması veya sanal düğüm kuralı nedeniyle silinemez."
                    .to_string()
            } else {
                let what = if count == 1 {
                    "Bu öğe".to_string()
                } else {
                    format!("Bu {} öğe", format_count(count as u64))
                };
                if is_perm {
                    format!("{what} diskten kalıcı olarak silinecek. Bu işlem geri alınamaz.")
                } else {
                    format!(
                        "{what} Geri Dönüşüm Kutusu'na taşınacak; gerekirse oradan geri yükleyebilirsiniz."
                    )
                }
            };
            ui.label(
                RichText::new(lead)
                    .size(12.5)
                    .color(if is_perm && has_deletable {
                        palette.danger
                    } else {
                        palette.text_secondary
                    }),
            );

            if has_deletable {
                ui.add_space(6.0);
                egui::Frame::NONE
                    .fill(palette.bg_canvas)
                    .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("delete_confirm_targets_scroll")
                            .max_height(190.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (i, item) in plan.deletable.iter().enumerate() {
                                    if i > 0 {
                                        ui.add_space(4.0);
                                    }
                                    target_row(ui, palette, item, accent_col);
                                }
                            });
                    });

                // Totals line
                let mut parts: Vec<String> = Vec::new();
                if count > 1 {
                    parts.push(format!(
                        "Toplam {}",
                        format_bytes(plan.total_allocated_bytes)
                    ));
                }
                // A single plain file needs no "1 dosya" line.
                let single_file = count == 1 && plan.total_dirs == 0;
                if !single_file {
                    if plan.total_files > 0 {
                        parts.push(format!("{} dosya", format_count(plan.total_files)));
                    }
                    if plan.total_dirs > 0 {
                        parts.push(format!("{} klasör", format_count(plan.total_dirs)));
                    }
                }
                let logical = format_bytes(plan.total_logical_bytes);
                if logical != format_bytes(plan.total_allocated_bytes) {
                    parts.push(format!("mantıksal {logical}"));
                }
                if !parts.is_empty() {
                    ui.label(
                        RichText::new(parts.join("  ·  "))
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                }
            }

            // Blocked critical system paths notice
            if !plan.blocked.is_empty() {
                ui.add_space(4.0);
                egui::Frame::NONE
                    .fill(palette.warning_bg)
                    .stroke(Stroke::new(1.0_f32, palette.warning_border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "{}  Koruma nedeniyle hariç tutuldu ({})",
                                icons::SHIELD,
                                plan.blocked.len()
                            ))
                            .strong()
                            .size(12.0)
                            .color(palette.warning_text),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("delete_confirm_blocked_scroll")
                            .max_height(80.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for b in &plan.blocked {
                                    let reason =
                                        b.safety.reason().unwrap_or("Kritik sistem yolu korumalı.");
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} — {reason}",
                                                b.full_path.to_string_lossy()
                                            ))
                                            .size(11.0)
                                            .color(palette.text_secondary),
                                        )
                                        .truncate(),
                                    );
                                }
                            });
                    });
            }

            // Explicit second-level confirmation checkboxes
            if has_deletable && (plan.has_warnings || is_perm) {
                ui.add_space(4.0);
                if plan.has_warnings {
                    ui.checkbox(
                        &mut state.confirmed_warning,
                        RichText::new("Sistem / özel bağlantı uyarısını okudum, devam et.")
                            .size(12.0)
                            .color(palette.warning_text),
                    );
                }
                if is_perm {
                    ui.checkbox(
                        &mut state.confirmed_permanent,
                        RichText::new("Bunun geri alınamayacağını anlıyorum.")
                            .size(12.0)
                            .color(palette.text_primary),
                    );
                }
            }
        });

        let can_proceed = has_deletable
            && (!is_perm || state.confirmed_permanent)
            && (!state.plan.has_warnings || state.confirmed_warning);

        dialog_footer(ui, palette, |ui| {
            if has_deletable {
                let btn = primary_button(state.plan.mode.action_button_tr(), accent_col);
                if ui.add_enabled(can_proceed, btn).clicked() {
                    outcome = DeleteConfirmOutcome::Confirmed;
                }
            }
            let cancel_label = if has_deletable { "Vazgeç" } else { "Kapat" };
            if ui.add(secondary_button(cancel_label, palette)).clicked() {
                outcome = DeleteConfirmOutcome::Cancelled;
            }
            if has_deletable && can_proceed && ui.input(|i| i.key_pressed(Key::Enter)) {
                outcome = DeleteConfirmOutcome::Confirmed;
            }
        });

        outcome
    });

    if resp.close_requested {
        DeleteConfirmOutcome::Cancelled
    } else {
        resp.inner
    }
}

/// One target row in the confirmation list: icon, name over path, size on the right.
fn target_row(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    item: &crate::file_ops::DeleteTargetItem,
    size_color: Color32,
) {
    ui.horizontal(|ui| {
        let (glyph, tint) = if item.is_dir {
            (icons::FOLDER, palette.folder_icon)
        } else {
            (icons::FILE, palette.file_icon)
        };
        ui.label(icons::tinted_fill(glyph, 18.0, tint));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format_bytes(item.allocated_size))
                    .strong()
                    .size(12.5)
                    .color(size_color),
            );
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::top_down(Align::Min), |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(&item.name)
                            .strong()
                            .size(12.5)
                            .color(palette.text_primary),
                    )
                    .truncate(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(item.full_path.to_string_lossy())
                            .size(11.0)
                            .color(palette.text_muted),
                    )
                    .truncate(),
                );
            });
        });
    });
    if let Some(warn_reason) = item.safety.reason() {
        ui.label(
            RichText::new(format!("{}  {warn_reason}", icons::WARNING))
                .size(11.0)
                .color(palette.warning_text),
        );
    }
}

/// Renders the live progress dialog while a batch deletion job runs on a background thread.
pub fn show_delete_progress_modal(
    ctx: &egui::Context,
    palette: ThemePalette,
    job: &mut ActiveDeleteJob,
) {
    let p = job.latest_progress.clone();
    let frac = p.display_fraction();
    if p.eta.is_some() {
        // Windows reports nothing while moving: keep the time-based estimate animating.
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
    let is_perm = job.mode == DeleteMode::Permanent;
    let accent_col = if is_perm { palette.danger } else { palette.accent };

    let spec = DialogSpec {
        id: "delete_progress",
        title: if is_perm {
            "Kalıcı olarak siliniyor"
        } else {
            "Geri Dönüşüm Kutusu'na taşınıyor"
        },
        icon: if is_perm { icons::WARNING } else { icons::TRASH },
        icon_color: accent_col,
        width: 440.0,
        closable: false,
    };

    show_dialog(ctx, palette, &spec, |ui| {
        dialog_body(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} / {} öğe",
                        format_count(p.completed as u64),
                        format_count(p.total as u64),
                    ))
                    .strong()
                    .size(12.5)
                    .color(palette.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}%{:.0}",
                            if is_perm { "" } else { "~" },
                            frac * 100.0
                        ))
                        .size(12.5)
                        .color(palette.text_secondary),
                    );
                });
            });

            // Slim custom progress track
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), 6.0),
                egui::Sense::hover(),
            );
            let painter = ui.painter();
            painter.rect_filled(rect, CornerRadius::same(3), palette.bar_track);
            if frac > 0.0 {
                let mut fill = rect;
                fill.set_width((rect.width() * frac).max(6.0));
                painter.rect_filled(fill, CornerRadius::same(3), accent_col);
            }

            let entries_text = match p.stage {
                DeleteStage::Deleting => format!(
                    "{} / {} dosya ve klasör silindi",
                    format_count(p.entries_done.min(p.entries_total)),
                    format_count(p.entries_total),
                ),
                DeleteStage::Counting => format!(
                    "Windows {} dosya ve klasörü sayıyor...",
                    format_count(p.entries_total)
                ),
                DeleteStage::Moving => {
                    "Taşınıyor (tahmini süre). Bu aşama durdurulamaz.".to_string()
                }
            };
            ui.label(
                RichText::new(entries_text)
                    .size(11.5)
                    .color(palette.text_secondary),
            );

            ui.add(
                egui::Label::new(
                    RichText::new(if p.current_path.is_empty() {
                        "Hazırlanıyor..."
                    } else {
                        p.current_path.as_str()
                    })
                    .size(11.0)
                    .color(palette.text_muted),
                )
                .truncate(),
            );

            if p.failed_so_far > 0 {
                ui.label(
                    RichText::new(format!(
                        "{} başarılı  ·  {} hata",
                        format_count(p.succeeded_so_far as u64),
                        format_count(p.failed_so_far as u64)
                    ))
                    .size(11.5)
                    .color(palette.warning_text),
                );
            }
        });

        dialog_footer(ui, palette, |ui| {
            if job.cancelling {
                let label = if p.stage == DeleteStage::Moving {
                    "Taşıma bitince durdurulacak"
                } else {
                    "Durduruluyor..."
                };
                ui.add_enabled(false, secondary_button(label, palette));
            } else if ui.add(secondary_button("Durdur", palette)).clicked() {
                job.request_cancel();
            }
        });
    });
}

/// Renders the batch deletion failure/completion report in a movable native OS window.
pub fn show_delete_report_modal(
    ctx: &egui::Context,
    palette: ThemePalette,
    report: &DeleteJobReport,
    open: &mut bool,
) {
    if !*open {
        return;
    }

    let mut is_open = *open;
    let viewport_id = egui::ViewportId::from_hash_of("dmap_delete_report_viewport");
    let builder = egui::ViewportBuilder::default()
        .with_title("Toplu Silme Hata Raporu — dmap")
        .with_icon(shared_window_icon())
        .with_inner_size([600.0, 380.0])
        .with_min_inner_size([420.0, 240.0])
        .with_resizable(true);

    let render_contents = |ui: &mut egui::Ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Başarılı: {}  ·  Başarısız: {}  ·  Süre: {}",
                    format_count(report.succeeded_nodes.len() as u64),
                    format_count(report.failed.len() as u64),
                    format_duration(report.elapsed),
                ))
                .strong()
                .size(12.0)
                .color(palette.text_primary),
            );
            if report.cancelled {
                ui.label(
                    RichText::new("(Kullanıcı tarafından durduruldu)")
                        .size(12.0)
                        .color(palette.warning_text),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .small_button(format!("{} Hataları Kopyala", icons::COPY))
                    .clicked()
                {
                    let mut out = String::new();
                    for f in &report.failed {
                        out.push_str(&format!("{}\t{}\n", f.path.display(), f.reason));
                    }
                    ui.ctx().copy_text(out);
                }
            });
        });

        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("delete_failure_report_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for f in &report.failed {
                    egui::Frame::NONE
                        .fill(palette.row_alt)
                        .inner_margin(Margin::symmetric(8, 5))
                        .corner_radius(CornerRadius::same(3))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(f.path.to_string_lossy())
                                    .monospace()
                                    .size(11.0)
                                    .color(palette.text_primary),
                            );
                            ui.label(
                                RichText::new(&f.reason)
                                    .size(11.0)
                                    .color(palette.danger),
                            );
                        });
                    ui.add_space(3.0);
                }
            });
    };

    ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            egui::Window::new("Toplu Silme Hata Raporu")
                .open(&mut is_open)
                .collapsible(false)
                .resizable(true)
                .default_width(580.0)
                .default_height(360.0)
                .min_width(400.0)
                .min_height(220.0)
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

    *open = is_open;
}
