//! Bottom resizable Cushion Treemap viewport with cached offscreen RGBA rendering,
//! $O(1)$ hit-testing, zero-rerender vector selection/hover overlays, rich hover tooltips,
//! clickable breadcrumb navigation, and live Cushion shading controls.

use std::sync::{Arc, RwLock};

use dmap_core::{ExtId, NodeId, SizeMetric, TreeArena};
use dmap_treemap::{CushionParams, TreemapPalettePreset, TreemapRect, TreemapRenderOptions};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Vec2,
};

use crate::colors::{ThemePalette, extension_category, extension_color};
use crate::format::{format_bytes, format_count, format_percentage};
use crate::icon::shared_window_icon;
use crate::icons;
use crate::tree_model::TreeViewModel;
use crate::treemap_worker::{TreemapCache, TreemapCacheKey};
use crate::ui::file_actions_ui::{FileCommand, show_node_context_menu};

/// User interaction events emitted by the Treemap viewport back to `DmapApp`.
#[derive(Debug, Default)]
pub struct TreemapActions {
    /// Single-clicked node (reveal & select in Directory Tree).
    pub reveal_node: Option<NodeId>,
    /// Target directory to zoom into (via double-click, breadcrumb, or header button).
    pub zoom_into: Option<NodeId>,
    /// Navigate up one directory level (via header button, empty-space right-click, or menu).
    pub zoom_out: bool,
    /// Currently hovered node under the pointer (drives live status bar preview).
    pub hovered_node: Option<NodeId>,
    /// Clear active extension highlight filter.
    pub clear_ext_filter: bool,
    /// File operation command emitted from the Treemap right-click context menu.
    pub file_command: Option<FileCommand>,
}

#[allow(clippy::too_many_arguments)]
pub fn show_treemap_pane(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena_arc: Option<&Arc<RwLock<TreeArena>>>,
    arena: Option<&TreeArena>,
    scan_revision: u64,
    tree_model: &TreeViewModel,
    size_metric: SizeMetric,
    children_presorted: bool,
    selected_ext: Option<ExtId>,
    palette_preset: TreemapPalettePreset,
    cushion_params: &mut CushionParams,
    settings_open: &mut bool,
    context_menu_node: &mut Option<NodeId>,
    busy_modifying: bool,
    cache: &mut TreemapCache,
) -> TreemapActions {
    let mut actions = TreemapActions::default();

    let available = ui.available_rect_before_wrap();
    ui.painter_at(available)
        .rect_filled(available, 0.0, palette.bg_canvas);

    let zoom_root = tree_model.root_node();
    let selected = tree_model.selected();

    // 1. Compact Treemap Header: Title, Zoom/Breadcrumb Trail, Extension Filter Pill, Stats & Settings
    const TM_HEADER_H: f32 = 26.0;
    egui::Frame::NONE
        .fill(palette.bg_elevated)
        .inner_margin(Margin::symmetric(10, 4))
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = TM_HEADER_H;
            ui.spacing_mut().button_padding = Vec2::new(7.0, 0.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), TM_HEADER_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(TM_HEADER_H);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                    ui.label(icons::tinted_fill(icons::TREEMAP, 13.5, palette.accent));
                    ui.label(
                        RichText::new("Cushion Treemap")
                            .strong()
                            .size(12.5)
                            .color(palette.text_primary),
                    );

                    if let Some(arena) = arena
                        && zoom_root.is_some()
                        && zoom_root.index() < arena.len()
                    {
                        let is_zoomed = zoom_root != arena.root();
                        if is_zoomed {
                            ui.separator();
                            if ui
                                .add(
                                    egui::Button::new((
                                        icons::tinted(
                                            icons::ARROW_UP,
                                            12.0,
                                            palette.text_secondary,
                                        ),
                                        RichText::new("Üst").size(12.0),
                                    ))
                                    .corner_radius(CornerRadius::same(4))
                                    .min_size(Vec2::new(0.0, 22.0)),
                                )
                                .on_hover_text("Bir üst klasöre çık (Backspace)")
                                .clicked()
                            {
                                actions.zoom_out = true;
                            }
                            ui.add_space(2.0);
                            let chain = tree_model.breadcrumb_chain(arena);
                            for (i, &crumb_id) in chain.iter().enumerate() {
                                if i > 0 {
                                    ui.label(icons::tinted(
                                        icons::BREADCRUMB,
                                        11.0,
                                        palette.text_muted,
                                    ));
                                }
                                let is_last = i + 1 == chain.len();
                                let name = arena.name(crumb_id);
                                let label = if is_last {
                                    RichText::new(name)
                                        .strong()
                                        .size(12.0)
                                        .color(palette.accent)
                                } else {
                                    RichText::new(name)
                                        .size(12.0)
                                        .color(palette.text_secondary)
                                };
                                let crumb = ui.add(egui::Button::new(label).frame(false));
                                if !is_last && crumb.on_hover_text("Bu klasöre git").clicked() {
                                    actions.zoom_into = Some(crumb_id);
                                }
                            }
                        }
                        if let Some(zoom_target) =
                            zoomable_dir_for_selection(selected, zoom_root, arena)
                        {
                            ui.separator();
                            if ui
                                .add(
                                    egui::Button::new((
                                        icons::tinted(icons::ZOOM_IN, 12.5, palette.accent),
                                        RichText::new("İçine Gir").size(12.0),
                                    ))
                                    .corner_radius(CornerRadius::same(4))
                                    .min_size(Vec2::new(0.0, 22.0)),
                                )
                                .on_hover_text(
                                    "Seçili klasöre yakınlaştır (Shift+Enter / Çift tıkla)",
                                )
                                .clicked()
                            {
                                actions.zoom_into = Some(zoom_target);
                            }
                        }

                        // Active extension filter pill
                        if let Some(ext_id) = selected_ext {
                            ui.separator();
                            let ext_label = match arena.extensions().resolve(ext_id) {
                                Some(ext) => format!(".{ext}"),
                                None => "[Uzantısız]".to_string(),
                            };
                            let ext_col = extension_color(arena.extensions().resolve(ext_id));
                            egui::Frame::NONE
                                .fill(palette.accent_soft)
                                .stroke(Stroke::new(1.0_f32, ext_col))
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(6, 0))
                                .show(ui, |ui| {
                                    ui.set_height(20.0);
                                    ui.horizontal_centered(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(
                                            RichText::new(format!("Vurgu: {ext_label}"))
                                                .size(11.0)
                                                .strong()
                                                .color(palette.text_primary),
                                        );
                                        if ui
                                            .add(
                                                egui::Button::new(icons::tinted(
                                                    icons::CLOSE,
                                                    11.0,
                                                    palette.text_secondary,
                                                ))
                                                .frame(false),
                                            )
                                            .on_hover_text("Uzantı vurgusunu temizle")
                                            .clicked()
                                        {
                                            actions.clear_ext_filter = true;
                                        }
                                    });
                                });
                        }
                    }

                    // Right-aligned telemetry + settings button
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.set_height(TM_HEADER_H);
                        let settings_btn = ui
                            .add(
                                egui::Button::new((
                                    icons::tinted(
                                        icons::SLIDERS,
                                        13.0,
                                        if *settings_open {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        },
                                    ),
                                    RichText::new("Treemap Ayarları").size(12.0).color(if *settings_open {
                                        palette.accent
                                    } else {
                                        palette.text_primary
                                    }),
                                ))
                                .fill(if *settings_open {
                                    palette.accent_soft
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if *settings_open {
                                        palette.accent.linear_multiply(0.55)
                                    } else {
                                        Color32::TRANSPARENT
                                    },
                                ))
                                .corner_radius(CornerRadius::same(4))
                                .min_size(Vec2::new(0.0, 22.0)),
                            )
                            .on_hover_text(
                                "Cushion gölgelendirme, ışık yönü ve boşluk ayarları",
                            );
                        if settings_btn.clicked() {
                            *settings_open = !*settings_open;
                        }

                        if cache.is_rendering() {
                            ui.spinner();
                        } else if let Some(img) = cache.image() {
                            ui.label(
                                RichText::new(format!(
                                    "{:.1} ms · {} kutu",
                                    img.stats.total_ms(),
                                    format_count(img.stats.leaf_count as u64)
                                ))
                                .monospace()
                                .size(11.0)
                                .color(palette.text_muted),
                            );
                        }
                    });
                },
            );
        });

    // 2. Canvas Viewport
    let canvas_rect = ui.available_rect_before_wrap().shrink(2.0);
    if canvas_rect.width() < 24.0 || canvas_rect.height() < 20.0 {
        return actions;
    }

    let (Some(arena_arc), Some(arena)) = (arena_arc, arena) else {
        ui.painter_at(canvas_rect).text(
            canvas_rect.center(),
            Align2::CENTER_CENTER,
            "Bir sürücü veya klasör tarandığında Cushion Treemap burada görünecektir.",
            FontId::proportional(12.5),
            palette.text_muted,
        );
        return actions;
    };

    if zoom_root.is_none()
        || zoom_root.index() >= arena.len()
        || size_metric.node_size(&arena[zoom_root]) == 0
    {
        ui.painter_at(canvas_rect).text(
            canvas_rect.center(),
            Align2::CENTER_CENTER,
            "Bu klasörde görselleştirilecek öğe yok.",
            FontId::proportional(12.0),
            palette.text_muted,
        );
        return actions;
    }

    // Request background render only when viewport pixel dimensions or cache key change.
    let ppp = ui.ctx().pixels_per_point().clamp(1.0, 4.0);
    let target_w = ((canvas_rect.width() * ppp).round() as u32).clamp(32, 3840);
    let target_h = ((canvas_rect.height() * ppp).round() as u32).clamp(24, 2160);
    let bg_rgb = [
        palette.bg_canvas.r(),
        palette.bg_canvas.g(),
        palette.bg_canvas.b(),
    ];

    let cache_key = TreemapCacheKey::new(
        scan_revision,
        zoom_root,
        target_w,
        target_h,
        size_metric,
        children_presorted,
        palette_preset,
        selected_ext,
        bg_rgb,
        *cushion_params,
    );

    cache.ensure_rendered(
        cache_key,
        arena_arc,
        TreemapRenderOptions {
            width: target_w,
            height: target_h,
            root: zoom_root,
            size_metric,
            children_presorted,
            cushion: *cushion_params,
            palette: palette_preset,
            highlight_ext: selected_ext,
            background_rgb: bg_rgb,
        },
    );

    let response = ui.allocate_rect(canvas_rect, Sense::click());
    let painter = ui.painter_at(canvas_rect);

    if let Some(tex) = cache.texture() {
        painter.image(
            tex.id(),
            canvas_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(canvas_rect, 0.0, palette.bg_canvas);
        painter.text(
            canvas_rect.center(),
            Align2::CENTER_CENTER,
            "Cushion Treemap oluşturuluyor...",
            FontId::proportional(12.0),
            palette.text_muted,
        );
    }

    // 3. Zero-rerender Vector Overlays + O(1) Hit-Testing & Bidirectional Sync
    if let Some(img) = cache.image()
        && img.width > 0
        && img.height > 0
        && img.root == zoom_root
    {
        // Selected node overlay (works for both individual files AND entire directory bounding boxes).
        if let Some(sel_id) = selected
            && sel_id != zoom_root
            && let Some((tm_rect, is_exact)) = img.visible_rect_for_node(sel_id, arena)
        {
            let screen_rect = map_image_rect_to_screen(tm_rect, img.width, img.height, canvas_rect);
            let inner_color = if is_exact {
                Color32::WHITE
            } else {
                // Amber-gold frame indicates the selected item is inside a collapsed sub-pixel folder.
                Color32::from_rgb(255, 212, 74)
            };
            draw_highlight_frame(&painter, screen_rect, inner_color, 2.0_f32, None);
        }

        // Pointer hover hit-testing in O(1) via `img.hit_buffer`.
        let hovered_node = if response.hovered()
            && let Some(pos) = response.hover_pos()
            && canvas_rect.contains(pos)
        {
            let u = ((pos.x - canvas_rect.left()) / canvas_rect.width()).clamp(0.0, 0.99999);
            let v = ((pos.y - canvas_rect.top()) / canvas_rect.height()).clamp(0.0, 0.99999);
            let px = (u * img.width as f32) as u32;
            let py = (v * img.height as f32) as u32;
            img.hit_test(px, py)
                .filter(|id| id.index() < arena.len())
        } else {
            None
        };

        actions.hovered_node = hovered_node;

        if let Some(hov_id) = hovered_node {
            if let Some(tm_rect) = img.rect_for_node(hov_id) {
                let screen_rect =
                    map_image_rect_to_screen(tm_rect, img.width, img.height, canvas_rect);
                let fill = Color32::from_rgba_unmultiplied(255, 255, 255, 26);
                let border = Color32::from_rgba_unmultiplied(255, 255, 255, 235);
                draw_highlight_frame(&painter, screen_rect, border, 1.5_f32, Some(fill));
            }

            // Click -> reveal & select in Directory Tree.
            if response.clicked() {
                actions.reveal_node = Some(hov_id);
            }

            // Right-click captures the clicked tile for the context menu and highlights it in the tree.
            if response.secondary_clicked() {
                *context_menu_node = Some(hov_id);
                actions.reveal_node = Some(hov_id);
            }

            // Double-click -> Zoom-In into clicked folder (or parent folder for files).
            if response.double_clicked() {
                let node = &arena[hov_id];
                let zoom_target = if node.is_dir() {
                    Some(hov_id)
                } else if node.parent.is_some() && node.parent != zoom_root {
                    Some(node.parent)
                } else {
                    None
                };
                if let Some(target) = zoom_target
                    && target != zoom_root
                {
                    actions.zoom_into = Some(target);
                }
            }
        } else if response.secondary_clicked() {
            *context_menu_node = None;
            if zoom_root != arena.root() {
                actions.zoom_out = true;
            }
        }

        // Attach shared right-click context menu to the Treemap canvas.
        let can_zoom_out = zoom_root != arena.root();
        response.context_menu(|ui| {
            if let Some(target_id) = *context_menu_node
                && target_id.is_some()
                && target_id.index() < arena.len()
            {
                let targets = if tree_model.is_node_selected(target_id) {
                    tree_model.selected_nodes()
                } else {
                    vec![target_id]
                };
                show_node_context_menu(
                    ui,
                    palette,
                    arena,
                    target_id,
                    &targets,
                    zoom_root,
                    can_zoom_out,
                    busy_modifying,
                    &mut actions.file_command,
                );
            } else if can_zoom_out
                && ui
                    .add(
                        egui::Button::new(format!(
                            "{} Üst Dizine Çık  (Backspace)",
                            icons::ARROW_UP
                        ))
                        .frame(false),
                    )
                    .clicked()
            {
                actions.zoom_out = true;
                ui.close();
            }
        });

        // Rich hover tooltip (only rendered while pointer hovers a valid tile and menu is closed).
        if let Some(hov_id) = hovered_node {
            let root_total = size_metric.node_size(&arena[zoom_root]).max(1);
            response.on_hover_ui_at_pointer(|ui| {
                show_tile_tooltip(ui, palette, arena, hov_id, root_total, size_metric);
            });
        }
    }

    // 4. Floating Cushion Settings Window (non-blocking, updates Treemap live)
    if *settings_open {
        show_cushion_settings_window(ui.ctx(), palette, cushion_params, settings_open);
    }

    actions
}

/// Resolves a zoomable directory target for the toolbar/header "İçine Gir" button.
pub fn zoomable_dir_for_selection(
    selected: Option<NodeId>,
    zoom_root: NodeId,
    arena: &TreeArena,
) -> Option<NodeId> {
    let sel = selected?;
    if sel.is_none() || sel.index() >= arena.len() {
        return None;
    }
    let node = &arena[sel];
    if node.is_dir() && sel != zoom_root {
        Some(sel)
    } else if !node.is_dir() && node.parent.is_some() && node.parent != zoom_root {
        Some(node.parent)
    } else {
        None
    }
}

fn map_image_rect_to_screen(
    tm_rect: TreemapRect,
    img_w: u32,
    img_h: u32,
    canvas: Rect,
) -> Rect {
    let sx = canvas.width() / img_w as f32;
    let sy = canvas.height() / img_h as f32;
    let min = Pos2::new(canvas.left() + tm_rect.x * sx, canvas.top() + tm_rect.y * sy);
    let max = Pos2::new(
        canvas.left() + tm_rect.right() * sx,
        canvas.top() + tm_rect.bottom() * sy,
    );
    Rect::from_min_max(min, max).intersect(canvas)
}

fn draw_highlight_frame(
    painter: &egui::Painter,
    rect: Rect,
    inner_color: Color32,
    width: f32,
    fill: Option<Color32>,
) {
    if rect.width() < 0.5 || rect.height() < 0.5 {
        return;
    }
    // Ensure tiny 1-2px tiles remain visibly highlighted without collapsing.
    let draw_rect = if rect.width() < 4.0 || rect.height() < 4.0 {
        Rect::from_center_size(
            rect.center(),
            Vec2::new(rect.width().max(4.0), rect.height().max(4.0)),
        )
    } else {
        rect
    };

    if let Some(fill_col) = fill {
        painter.rect_filled(draw_rect, 0.0, fill_col);
    }

    // Outer dark halo for high contrast on bright pastel tiles
    painter.rect_stroke(
        draw_rect.expand(1.0),
        0.0,
        Stroke::new(width + 1.5_f32, Color32::from_rgba_unmultiplied(10, 12, 16, 210)),
        StrokeKind::Inside,
    );
    // Crisp inner highlight border
    painter.rect_stroke(
        draw_rect,
        0.0,
        Stroke::new(width, inner_color),
        StrokeKind::Inside,
    );
}

fn show_tile_tooltip(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    arena: &TreeArena,
    node_id: NodeId,
    root_total: u64,
    size_metric: SizeMetric,
) {
    ui.set_max_width(420.0);
    let node = &arena[node_id];
    let name = arena.name(node_id);
    let ext = arena.extension(node_id);
    let active_sz = size_metric.node_size(node);
    let pct = (active_sz as f64 / root_total as f64) * 100.0;

    ui.horizontal(|ui| {
        let swatch_color = if node.is_dir() {
            palette.folder_icon
        } else {
            extension_color(ext)
        };
        let (swatch_rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
        ui.painter()
            .rect_filled(swatch_rect, CornerRadius::same(2), swatch_color);

        ui.label(
            RichText::new(name)
                .strong()
                .size(12.5)
                .color(palette.text_primary),
        );
    });

    ui.label(
        RichText::new(arena.full_path_string(node_id))
            .monospace()
            .size(10.5)
            .color(palette.text_secondary),
    );
    ui.separator();

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "Diskteki: {}  ·  Mantıksal: {}  ({})",
                format_bytes(node.allocated_size),
                format_bytes(node.logical_size),
                format_percentage(pct),
            ))
            .size(11.5)
            .color(palette.text_primary),
        );
    });

    if node.is_dir() {
        ui.label(
            RichText::new(format!(
                "Klasör · {} dosya, {} alt klasör  (Çift tıkla: içine gir)",
                format_count(u64::from(node.file_count)),
                format_count(u64::from(node.dir_count)),
            ))
            .size(11.0)
            .color(palette.text_muted),
        );
    } else {
        let ext_text = match ext {
            Some(e) => format!(".{e} ({})", extension_category(Some(e))),
            None => "Uzantısız dosya".to_string(),
        };
        ui.label(
            RichText::new(format!("{ext_text}  ·  Tıkla: ağaçta göster"))
                .size(11.0)
                .color(palette.text_muted),
        );
    }
}

fn show_cushion_settings_window(
    ctx: &egui::Context,
    palette: ThemePalette,
    params: &mut CushionParams,
    open: &mut bool,
) {
    let mut is_open = *open;
    let viewport_id = egui::ViewportId::from_hash_of("dmap_cushion_settings_viewport");
    let builder = egui::ViewportBuilder::default()
        .with_title("Cushion Treemap Görünüm Ayarları — dmap")
        .with_icon(shared_window_icon())
        .with_inner_size([360.0, 320.0])
        .with_min_inner_size([320.0, 290.0])
        .with_resizable(true);

    let mut render_contents = |ui: &mut egui::Ui| {
        ui.spacing_mut().slider_width = 165.0;

        egui::Grid::new("cushion_settings_grid")
            .num_columns(2)
            .spacing(Vec2::new(10.0, 6.0))
            .show(ui, |ui| {
                ui.label("Yastık Yüksekliği:");
                ui.add(
                    egui::Slider::new(&mut params.height, 0.0..=1.1)
                        .fixed_decimals(2)
                        .step_by(0.02),
                );
                ui.end_row();

                ui.label("Derinlik Ölçeği:");
                ui.add(
                    egui::Slider::new(&mut params.scale_factor, 0.45..=0.96)
                        .fixed_decimals(2)
                        .step_by(0.01),
                );
                ui.end_row();

                ui.label("Ortam Işığı:");
                ui.add(
                    egui::Slider::new(&mut params.ambient, 0.02..=0.55)
                        .fixed_decimals(2)
                        .step_by(0.01),
                );
                ui.end_row();

                ui.label("Parlaklık:");
                ui.add(
                    egui::Slider::new(&mut params.brightness, 0.55..=1.25)
                        .fixed_decimals(2)
                        .step_by(0.02),
                );
                ui.end_row();

                ui.label("Işık Yönü X:");
                ui.add(
                    egui::Slider::new(&mut params.light_dir[0], -1.6..=1.6)
                        .fixed_decimals(2)
                        .step_by(0.05),
                );
                ui.end_row();

                ui.label("Işık Yönü Y:");
                ui.add(
                    egui::Slider::new(&mut params.light_dir[1], -1.6..=1.6)
                        .fixed_decimals(2)
                        .step_by(0.05),
                );
                ui.end_row();

                ui.label("Klasör Boşluğu (px):");
                ui.add(
                    egui::Slider::new(&mut params.padding, 0.0..=3.0)
                        .fixed_decimals(1)
                        .step_by(0.5),
                );
                ui.end_row();

                ui.label("Piksel Eşiği (px):");
                ui.add(
                    egui::Slider::new(&mut params.min_node_px, 1.0..=4.0)
                        .fixed_decimals(1)
                        .step_by(0.5),
                );
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.checkbox(
            &mut params.grid_lines,
            "İnce hücre ayırıcı çizgileri göster",
        );

        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Varsayılanlara Sıfırla").clicked() {
                *params = CushionParams::default();
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("Anlık güncellenir")
                        .size(11.0)
                        .color(palette.text_muted),
                );
            });
        });
    };

    ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            egui::Window::new("Cushion Treemap Görünüm Ayarları")
                .open(&mut is_open)
                .resizable(false)
                .collapsible(false)
                .default_width(320.0)
                .show(ui.ctx(), |ui| render_contents(ui));
        } else {
            if ui.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape)) {
                is_open = false;
            }
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(palette.bg_surface)
                        .inner_margin(Margin::same(12)),
                )
                .show(ui, |ui| render_contents(ui));
        }
    });

    *open = is_open;
}
