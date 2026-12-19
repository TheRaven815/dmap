//! Native OS Settings window (draggable outside the main window) with a modern 2-column
//! sidebar navigation shell, pinned footer, live Cushion Treemap shader preview, interactive
//! exclude-rule chips, and keyboard shortcuts reference.

use std::time::{Duration, Instant};

use dmap_core::{ExcludeMatcher, SizeMetric, SizeUnit, format_bytes_with_unit};
use dmap_treemap::{
    CushionParams, CushionSurface, TreemapPalettePreset, extension_rgb_for_preset,
};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Key, Layout, Margin, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};

use crate::colors::{ThemeMode, ThemePalette};
use crate::file_ops::{copy_paths_to_clipboard, reveal_in_explorer};
use crate::icon::shared_window_icon;
use crate::icons;
use crate::settings::AppSettings;
use crate::update_checker::{InstallState, UpdateCheckState};

/// Navigation categories in the left sidebar of the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Treemap,
    Excludes,
    System,
}

impl SettingsTab {
    const ALL: [Self; 4] = [Self::General, Self::Treemap, Self::Excludes, Self::System];

    const fn label(self) -> &'static str {
        match self {
            Self::General => "Genel & Görünüm",
            Self::Treemap => "Treemap & Renkler",
            Self::Excludes => "Hariç Tutma",
            Self::System => "Sistem & Kısayollar",
        }
    }

    const fn icon(self) -> &'static str {
        match self {
            Self::General => icons::SLIDERS,
            Self::Treemap => icons::TREEMAP,
            Self::Excludes => icons::PROHIBIT,
            Self::System => icons::INFO,
        }
    }
}

/// Persistent UI state for the Settings window (active tab, quick-add input, live preview cache).
#[derive(Default)]
pub struct SettingsModalState {
    pub open: bool,
    pub active_tab: SettingsTab,
    pub new_rule_input: String,
    pub copied_path_at: Option<Instant>,
    pub reveal_error: Option<String>,
    preview_cache_key: Option<(TreemapPalettePreset, [u32; 9], [u8; 3])>,
    preview_texture: Option<TextureHandle>,
}

/// Mutable references to the application preferences edited inside the Settings window.
pub struct SettingsData<'a> {
    pub theme_mode: &'a mut ThemeMode,
    pub size_unit: &'a mut SizeUnit,
    pub size_metric: &'a mut SizeMetric,
    pub show_free_space: &'a mut bool,
    pub show_unknown_space: &'a mut bool,
    pub palette_preset: &'a mut TreemapPalettePreset,
    pub cushion_params: &'a mut CushionParams,
    pub exclude_text: &'a mut String,
    pub exclude_patterns: &'a mut Vec<String>,
    pub check_updates_on_startup: &'a mut bool,
    pub update_state: &'a UpdateCheckState,
    /// In-app installer progress for the available release (`Idle` when not applicable).
    pub install_state: InstallState,
    /// `true` when this copy can download and install the available release itself.
    pub can_self_update: bool,
}

/// Actions returned when the user modifies preferences in the Settings window.
#[derive(Debug, Default)]
pub struct SettingsActions {
    pub changed: bool,
    pub theme_changed: bool,
    pub unit_changed: bool,
    pub size_metric_changed: Option<SizeMetric>,
    pub space_nodes_toggled: bool,
    pub palette_changed: bool,
    pub check_updates_now: bool,
    pub start_update_download: bool,
    pub install_update: bool,
    pub open_url: Option<String>,
}

const SAMPLE_EXTS: [Option<&str>; 8] = [
    Some("mp4"),
    Some("mp3"),
    Some("png"),
    Some("zip"),
    Some("iso"),
    Some("exe"),
    Some("rs"),
    Some("pdf"),
];

const QUICK_EXCLUDES: [&str; 8] = [
    "node_modules",
    ".git",
    "target",
    "*.tmp",
    "__pycache__",
    "$Recycle.Bin",
    ".venv",
    "dist",
];

/// Sample byte count (`1.5 GiB` = `1,610,612,736` bytes) that highlights IEC vs SI vs Windows differences.
const UNIT_SAMPLE_BYTES: u64 = 1_610_612_736;

const PREVIEW_W: usize = 360;
const PREVIEW_H: usize = 104;

pub fn show_settings_window(
    ctx: &egui::Context,
    palette: ThemePalette,
    state: &mut SettingsModalState,
    data: &mut SettingsData<'_>,
) -> SettingsActions {
    let mut actions = SettingsActions::default();
    if !state.open {
        return actions;
    }

    let mut is_open = state.open;
    let viewport_id = egui::ViewportId::from_hash_of("dmap_settings_viewport");
    let builder = egui::ViewportBuilder::default()
        .with_title("Ayarlar — dmap")
        .with_icon(shared_window_icon())
        .with_inner_size([760.0, 560.0])
        .with_min_inner_size([680.0, 480.0])
        .with_resizable(true);

    let mut render_shell = |ui: &mut egui::Ui, close_flag: &mut bool| {
        // 1. Pinned Bottom Action Footer (always visible, never scrolled out of view)
        egui::Panel::bottom("settings_pinned_footer")
            .exact_size(48.0)
            .frame(
                egui::Frame::NONE
                    .fill(palette.bg_canvas)
                    .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().interact_size.y = 28.0;
                        ui.label(icons::tinted(icons::CHECK, 14.0, palette.success));
                        ui.label(
                            RichText::new("Değişiklikler anında kaydedilir")
                                .size(12.0)
                                .color(palette.text_secondary),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.spacing_mut().interact_size.y = 28.0;

                            let close_btn = egui::Button::new(
                                RichText::new("Kapat")
                                    .size(12.5)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(palette.accent)
                            .stroke(Stroke::new(1.0_f32, palette.accent))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(80.0, 28.0));
                            if ui.add(close_btn).clicked() {
                                *close_flag = false;
                            }

                            let reset_btn = egui::Button::new(
                                RichText::new(format!("{} Varsayılanlara Sıfırla", icons::RESET))
                                    .size(12.0)
                                    .color(palette.text_primary),
                            )
                            .fill(palette.bg_elevated)
                            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 28.0));
                            if ui
                                .add(reset_btn)
                                .on_hover_text("Tüm ayarları fabrika varsayılanlarına döndür")
                                .clicked()
                            {
                                reset_all_to_defaults(data, &mut actions);
                            }
                        });
                    },
                );
            });

        // 2. Left Category Navigation Sidebar
        let active_rule_count = ExcludeMatcher::from_patterns(data.exclude_patterns).len();
        egui::Panel::left("settings_nav_sidebar")
            .exact_size(198.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(palette.bg_canvas)
                    .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                    .inner_margin(Margin::symmetric(12, 16)),
            )
            .show(ui, |ui| {
                // Header
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    ui.label(icons::tinted(icons::SETTINGS, 18.0, palette.accent));
                    ui.label(
                        RichText::new("Ayarlar")
                            .size(16.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new("dmap tercihleri")
                        .size(11.5)
                        .color(palette.text_muted),
                );
                ui.add_space(14.0);

                // Navigation Tabs
                ui.spacing_mut().item_spacing.y = 4.0;
                for tab in SettingsTab::ALL {
                    let selected = state.active_tab == tab;
                    let badge = (tab == SettingsTab::Excludes && active_rule_count > 0)
                        .then_some(active_rule_count);
                    if sidebar_nav_item(ui, palette, tab.icon(), tab.label(), selected, badge) {
                        state.active_tab = tab;
                    }
                }

                // Bottom version metadata
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.label(
                        RichText::new(format!("dmap v{}", env!("CARGO_PKG_VERSION")))
                            .monospace()
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                });
            });

        // 3. Right Content Area (clean scrollable cards per category)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(palette.bg_surface)
                    .inner_margin(Margin::symmetric(22, 18)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("settings_tab_scroll", state.active_tab as u8))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                        match state.active_tab {
                            SettingsTab::General => {
                                render_general_tab(ui, palette, data, &mut actions);
                            }
                            SettingsTab::Treemap => {
                                render_treemap_tab(ui, palette, state, data, &mut actions);
                            }
                            SettingsTab::Excludes => {
                                render_excludes_tab(ui, palette, state, data, &mut actions);
                            }
                            SettingsTab::System => {
                                render_system_tab(ui, palette, state, data, &mut actions);
                            }
                        }

                        ui.add_space(6.0);
                    });
            });
    };

    ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
        if class == egui::ViewportClass::EmbeddedWindow {
            let mut keep_open = true;
            egui::Window::new("Ayarlar — dmap")
                .open(&mut is_open)
                .resizable(true)
                .collapsible(false)
                .default_size([760.0, 560.0])
                .min_size([680.0, 480.0])
                .frame(egui::Frame::window(ui.style()).inner_margin(Margin::ZERO))
                .show(ui.ctx(), |ui| {
                    render_shell(ui, &mut keep_open);
                });
            if !keep_open {
                is_open = false;
            }
        } else {
            let wants_kb = ui.ctx().egui_wants_keyboard_input();
            if ui.input(|i| {
                i.viewport().close_requested() || (!wants_kb && i.key_pressed(Key::Escape))
            }) {
                is_open = false;
            }
            render_shell(ui, &mut is_open);
        }
    });

    state.open = is_open;
    actions
}

fn reset_all_to_defaults(data: &mut SettingsData<'_>, actions: &mut SettingsActions) {
    let def = AppSettings::default();
    if *data.theme_mode != def.theme_mode {
        *data.theme_mode = def.theme_mode;
        actions.theme_changed = true;
    }
    if *data.size_unit != def.size_unit {
        *data.size_unit = def.size_unit;
        actions.unit_changed = true;
    }
    if *data.size_metric != def.size_metric {
        *data.size_metric = def.size_metric;
        actions.size_metric_changed = Some(def.size_metric);
    }
    if *data.show_free_space != def.show_free_space
        || *data.show_unknown_space != def.show_unknown_space
    {
        *data.show_free_space = def.show_free_space;
        *data.show_unknown_space = def.show_unknown_space;
        actions.space_nodes_toggled = true;
    }
    if *data.palette_preset != def.palette_preset {
        *data.palette_preset = def.palette_preset;
        actions.palette_changed = true;
    }
    *data.cushion_params = def.cushion_params;
    *data.check_updates_on_startup = def.check_updates_on_startup;
    data.exclude_text.clear();
    data.exclude_patterns.clear();
    actions.changed = true;
}

// ============================================================================
// Tab 1: General & Appearance
// ============================================================================

fn render_general_tab(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    data: &mut SettingsData<'_>,
    actions: &mut SettingsActions,
) {
    tab_header(
        ui,
        palette,
        "Genel & Görünüm",
        "Tema, boyut birimi standardı ve sürücü analizi tercihlerini yapılandırın.",
    );

    // 1. Theme Mode — 3 equal visual cards
    setting_card(ui, palette, |ui| {
        card_heading(ui, palette, "Tema Modu", "Arayüz renk temasını seçin.");
        ui.add_space(6.0);

        let gap = 8.0_f32;
        let total_w = ui.available_width();
        let card_w = ((total_w - gap * 2.0) / 3.0).max(110.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for mode in ThemeMode::ALL {
                let (icon, desc) = match mode {
                    ThemeMode::System => (icons::MONITOR, "Windows temasını izle"),
                    ThemeMode::Dark => (icons::MOON, "Göz yormayan koyu"),
                    ThemeMode::Light => (icons::SUN, "Aydınlık arayüz"),
                };
                let selected = *data.theme_mode == mode;
                if theme_option_card(ui, palette, card_w, icon, mode.label_tr(), desc, selected)
                    && !selected
                {
                    *data.theme_mode = mode;
                    actions.theme_changed = true;
                    actions.changed = true;
                }
            }
        });
    });

    // 2. Size Unit Standard & Default Metric
    setting_card(ui, palette, |ui| {
        card_heading(
            ui,
            palette,
            "Boyut Birimi & Metrik",
            "Dosya ve klasör boyutlarının tablolar ile treemap üzerinde nasıl hesaplanıp gösterileceği.",
        );
        ui.add_space(6.0);

        let unit_specs = [
            (
                SizeUnit::BinaryIec,
                "IEC İkili (1024)",
                "KiB / MiB / GiB — teknik ikili standart",
            ),
            (
                SizeUnit::DecimalSi,
                "SI Ondalık (1000)",
                "KB / MB / GB — disk üreticisi standardı",
            ),
            (
                SizeUnit::WindowsBinary,
                "Windows Stili (1024)",
                "KB / MB / GB — Dosya Gezgini ile uyumlu",
            ),
        ];

        ui.spacing_mut().item_spacing.y = 4.0;
        for (unit, title, desc) in unit_specs {
            let selected = *data.size_unit == unit;
            let sample = format_bytes_with_unit(UNIT_SAMPLE_BYTES, unit);
            if radio_option_row(ui, palette, title, desc, Some(&sample), selected) && !selected {
                *data.size_unit = unit;
                actions.unit_changed = true;
                actions.changed = true;
            }
        }

        ui.add_space(6.0);
        subtle_divider(ui, palette);
        ui.add_space(6.0);

        // Default Size Metric segmented toggle row
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new("Varsayılan Boyut Metriği")
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new("Sıralama ve treemap alanı için diskteki küme veya mantıksal boyut.")
                        .size(11.5)
                        .color(palette.text_secondary),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(new_metric) =
                    segmented_metric_toggle(ui, palette, *data.size_metric)
                {
                    *data.size_metric = new_metric;
                    actions.size_metric_changed = Some(new_metric);
                    actions.changed = true;
                }
            });
        });
    });

    // 3. Volume Analysis Virtual Space Nodes
    setting_card(ui, palette, |ui| {
        card_heading(
            ui,
            palette,
            "Sürücü Analizi & Sanal Öğeler",
            "Tam sürücü taramalarında dosya sisteminin dışındaki alanların görünürlüğü.",
        );
        ui.add_space(6.0);

        if toggle_row(
            ui,
            palette,
            "Boş Disk Alanını Göster ([Boş Alan])",
            "Sürücüdeki kullanılmayan boş kapasiteyi ağaç ve treemap içinde ayrı bir öğe olarak listeler.",
            data.show_free_space,
        ) {
            actions.space_nodes_toggled = true;
            actions.changed = true;
        }

        ui.add_space(4.0);
        subtle_divider(ui, palette);
        ui.add_space(4.0);

        if toggle_row(
            ui,
            palette,
            "Bilinmeyen / Ayrılmış Alanı Göster",
            "Gölge kopyalar, NTFS meta verileri veya erişilemeyen sistem bloklarının kapladığı farkı hesaplar.",
            data.show_unknown_space,
        ) {
            actions.space_nodes_toggled = true;
            actions.changed = true;
        }
    });
}

// ============================================================================
// Tab 2: Treemap & Colors
// ============================================================================

fn render_treemap_tab(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    state: &mut SettingsModalState,
    data: &mut SettingsData<'_>,
    actions: &mut SettingsActions,
) {
    tab_header(
        ui,
        palette,
        "Treemap & Renkler",
        "Uzantı renk paletini ve van Wijk Cushion 3D gölgelendirme parametrelerini canlı önizleme ile ayarlayın.",
    );

    // 1. Live Cushion Treemap Preview + Quick Shading Presets
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Canlı Cushion Önizleme")
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let presets: [(&str, CushionParams); 4] = [
                    (
                        "Derin 3D",
                        CushionParams {
                            height: 0.78,
                            scale_factor: 0.88,
                            ambient: 0.12,
                            brightness: 0.96,
                            ..*data.cushion_params
                        },
                    ),
                    (
                        "Yumuşak",
                        CushionParams {
                            height: 0.34,
                            scale_factor: 0.80,
                            ambient: 0.28,
                            brightness: 0.94,
                            ..*data.cushion_params
                        },
                    ),
                    (
                        "Düz",
                        CushionParams {
                            height: 0.0,
                            scale_factor: 0.85,
                            ambient: 0.45,
                            brightness: 0.95,
                            ..*data.cushion_params
                        },
                    ),
                    ("Varsayılan", CushionParams::default()),
                ];
                for (label, target) in presets {
                    let is_match = (data.cushion_params.height - target.height).abs() < 0.02
                        && (data.cushion_params.ambient - target.ambient).abs() < 0.02
                        && (data.cushion_params.brightness - target.brightness).abs() < 0.02;
                    let fill = if is_match {
                        palette.accent_soft
                    } else {
                        palette.bg_elevated
                    };
                    let stroke = if is_match {
                        palette.accent
                    } else {
                        palette.border_subtle
                    };
                    let btn = egui::Button::new(
                        RichText::new(label)
                            .size(11.0)
                            .color(if is_match {
                                palette.accent
                            } else {
                                palette.text_secondary
                            }),
                    )
                    .fill(fill)
                    .stroke(Stroke::new(1.0_f32, stroke))
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(0.0, 22.0));
                    if ui.add(btn).clicked() {
                        *data.cushion_params = target;
                        actions.changed = true;
                    }
                }
            });
        });

        ui.add_space(6.0);
        render_live_cushion_preview(ui, palette, state, *data.palette_preset, *data.cushion_params);
    });

    // 2. Color Palette Picker (all 5 palettes visible with inline color swatches)
    setting_card(ui, palette, |ui| {
        card_heading(
            ui,
            palette,
            "Renk Paleti",
            "Treemap kutuları ve uzantı dağılımı renk şeması.",
        );
        ui.add_space(6.0);

        ui.spacing_mut().item_spacing.y = 4.0;
        for preset in TreemapPalettePreset::ALL {
            let selected = *data.palette_preset == preset;
            if palette_option_row(ui, palette, preset, selected) && !selected {
                *data.palette_preset = preset;
                actions.palette_changed = true;
                actions.changed = true;
            }
        }
    });

    // 3. Cushion Shading Fine-Tuning Sliders
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new("Cushion Gölgelendirme İnce Ayarları")
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new("Yükseklik, ışık yönü ve klasör çerçeveleme parametreleri.")
                        .size(11.5)
                        .color(palette.text_secondary),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let reset_tm = egui::Button::new(
                    RichText::new(format!("{} Sıfırla", icons::RESET))
                        .size(11.5)
                        .color(palette.text_secondary),
                )
                .fill(palette.bg_elevated)
                .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                .corner_radius(CornerRadius::same(5))
                .min_size(Vec2::new(0.0, 24.0));
                if ui
                    .add(reset_tm)
                    .on_hover_text("Yalnızca Cushion parametrelerini varsayılana döndür")
                    .clicked()
                {
                    *data.cushion_params = CushionParams::default();
                    actions.changed = true;
                }
            });
        });

        ui.add_space(8.0);
        let slider_w = (ui.available_width() - 255.0).clamp(140.0, 260.0);
        ui.spacing_mut().slider_width = slider_w;

        egui::Grid::new("settings_cushion_sliders_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .min_col_width(155.0)
            .show(ui, |ui| {
                slider_label(ui, palette, "Cushion Yoğunluğu (h)", "3D kabartma derinliği");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.height, 0.0..=1.2)
                            .fixed_decimals(2)
                            .step_by(0.02),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(
                    ui,
                    palette,
                    "Derinlik Azalması (f)",
                    "Alt klasörlerde kabartma oranı",
                );
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.scale_factor, 0.40..=0.98)
                            .fixed_decimals(2)
                            .step_by(0.01),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(ui, palette, "Ortam Işığı", "Gölge alanların taban parlaklığı");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.ambient, 0.05..=0.60)
                            .fixed_decimals(2)
                            .step_by(0.01),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(ui, palette, "Parlaklık", "Genel yüzey aydınlatma çarpanı");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.brightness, 0.50..=1.35)
                            .fixed_decimals(2)
                            .step_by(0.02),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(ui, palette, "Klasör Boşluğu (px)", "Klasör sınır boşluğu");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.padding, 0.0..=3.0)
                            .fixed_decimals(1)
                            .step_by(0.5),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(
                    ui,
                    palette,
                    "Piksel Eşiği (px)",
                    "Altındaki çok küçük öğeleri birleştirir",
                );
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.min_node_px, 1.0..=4.0)
                            .fixed_decimals(1)
                            .step_by(0.5),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(ui, palette, "Işık Yönü X", "Yatay ışık açısı (- sol, + sağ)");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.light_dir[0], -1.6..=1.6)
                            .fixed_decimals(2)
                            .step_by(0.05),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();

                slider_label(ui, palette, "Işık Yönü Y", "Dikey ışık açısı (- üst, + alt)");
                if ui
                    .add(
                        egui::Slider::new(&mut data.cushion_params.light_dir[1], -1.6..=1.6)
                            .fixed_decimals(2)
                            .step_by(0.05),
                    )
                    .changed()
                {
                    actions.changed = true;
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        subtle_divider(ui, palette);
        ui.add_space(6.0);

        if toggle_row(
            ui,
            palette,
            "Hücre Kenarlık Çizgileri (Grid)",
            "Treemap kutuları arasında ince ayırıcı kenarlık çizgileri gösterir.",
            &mut data.cushion_params.grid_lines,
        ) {
            actions.changed = true;
        }
    });
}

/// Renders a genuine 2-level nested Cushion Treemap sample using `dmap_treemap::CushionSurface`
/// and caches the rasterized RGBA8 texture until palette, cushion params, or theme background change.
fn render_live_cushion_preview(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    state: &mut SettingsModalState,
    preset: TreemapPalettePreset,
    params: CushionParams,
) {
    let bg_rgb = [
        palette.bg_canvas.r(),
        palette.bg_canvas.g(),
        palette.bg_canvas.b(),
    ];
    let key = (preset, params.cache_key(), bg_rgb);
    if state.preview_cache_key != Some(key) || state.preview_texture.is_none() {
        let img = rasterize_cushion_preview(preset, params, bg_rgb);
        let tex = ui
            .ctx()
            .load_texture("dmap_settings_cushion_preview", img, TextureOptions::LINEAR);
        state.preview_texture = Some(tex);
        state.preview_cache_key = Some(key);
    }

    let width = ui.available_width();
    let height = 104.0_f32;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());

    // Outer framed container
    ui.painter().rect_filled(rect, CornerRadius::same(6), palette.bg_canvas);
    if let Some(tex) = state.preview_texture.as_ref() {
        let inner = rect.shrink(1.0);
        ui.painter().image(
            tex.id(),
            inner,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        // Subtle labels on the largest sample tiles so the preview reads immediately
        let label_tiles: [(&str, f32, f32); 5] = [
            (".mp4", 0.21, 0.34),
            (".exe", 0.21, 0.80),
            (".zip", 0.56, 0.30),
            (".rs", 0.56, 0.78),
            (".iso", 0.84, 0.28),
        ];
        for (lbl, nx, ny) in label_tiles {
            let pos = Pos2::new(inner.left() + inner.width() * nx, inner.top() + inner.height() * ny);
            ui.painter().text(
                pos + Vec2::new(1.0, 1.0),
                Align2::CENTER_CENTER,
                lbl,
                FontId::monospace(10.5),
                Color32::from_rgba_unmultiplied(0, 0, 0, 145),
            );
            ui.painter().text(
                pos,
                Align2::CENTER_CENTER,
                lbl,
                FontId::monospace(10.5),
                Color32::from_rgba_unmultiplied(255, 255, 255, 220),
            );
        }
    }
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, palette.border_subtle),
        StrokeKind::Inside,
    );
}

fn rasterize_cushion_preview(
    preset: TreemapPalettePreset,
    params: CushionParams,
    bg_rgb: [u8; 3],
) -> ColorImage {
    let mut pixels = vec![Color32::from_rgb(bg_rgb[0], bg_rgb[1], bg_rgb[2]); PREVIEW_W * PREVIEW_H];
    let w = PREVIEW_W as f64;
    let h = PREVIEW_H as f64;
    let pad = f64::from(params.padding.clamp(0.0, 3.0));

    // Three top-level sample folders, each containing nested leaf tiles
    struct FolderSpec<'a> {
        bounds: [f64; 4], // normalized [x0, y0, x1, y1]
        leaves: &'a [([f64; 4], Option<&'a str>)],
    }

    const FOLDERS: [FolderSpec<'static>; 3] = [
        FolderSpec {
            bounds: [0.0, 0.0, 0.43, 1.0],
            leaves: &[
                ([0.0, 0.0, 1.0, 0.62], Some("mp4")),
                ([0.0, 0.62, 0.62, 1.0], Some("exe")),
                ([0.62, 0.62, 1.0, 1.0], Some("png")),
            ],
        },
        FolderSpec {
            bounds: [0.43, 0.0, 0.72, 1.0],
            leaves: &[
                ([0.0, 0.0, 1.0, 0.56], Some("zip")),
                ([0.0, 0.56, 0.64, 1.0], Some("rs")),
                ([0.64, 0.56, 1.0, 1.0], Some("pdf")),
            ],
        },
        FolderSpec {
            bounds: [0.72, 0.0, 1.0, 1.0],
            leaves: &[
                ([0.0, 0.0, 1.0, 0.52], Some("iso")),
                ([0.0, 0.52, 0.55, 1.0], Some("mp3")),
                ([0.55, 0.52, 1.0, 0.78], Some("db")),
                ([0.55, 0.78, 1.0, 1.0], Some("log")),
            ],
        },
    ];

    let h0 = params.height.max(0.0);
    let h1 = h0 * params.scale_factor.clamp(0.1, 1.0);

    for folder in &FOLDERS {
        let fx0 = folder.bounds[0] * w + pad * 0.5;
        let fy0 = folder.bounds[1] * h + pad * 0.5;
        let fx1 = (folder.bounds[2] * w - pad * 0.5).max(fx0 + 2.0);
        let fy1 = (folder.bounds[3] * h - pad * 0.5).max(fy0 + 2.0);
        let fw = fx1 - fx0;
        let fh = fy1 - fy0;
        let folder_surface = CushionSurface::FLAT.with_ridge(fx0, fx1, fy0, fy1, h0);

        for (lb, ext) in folder.leaves {
            let lx0 = fx0 + lb[0] * fw;
            let ly0 = fy0 + lb[1] * fh;
            let lx1 = fx0 + lb[2] * fw;
            let ly1 = fy0 + lb[3] * fh;
            let leaf_surface = folder_surface.with_ridge(lx0, lx1, ly0, ly1, h1);
            let base_rgb = extension_rgb_for_preset(*ext, preset);

            let ix0 = (lx0.floor() as isize).clamp(0, PREVIEW_W as isize) as usize;
            let iy0 = (ly0.floor() as isize).clamp(0, PREVIEW_H as isize) as usize;
            let ix1 = (lx1.ceil() as isize).clamp(0, PREVIEW_W as isize) as usize;
            let iy1 = (ly1.ceil() as isize).clamp(0, PREVIEW_H as isize) as usize;

            for py in iy0..iy1 {
                let row_offset = py * PREVIEW_W;
                let is_border_y = params.grid_lines && (py == iy0 || py + 1 == iy1);
                for px in ix0..ix1 {
                    let is_border_x = params.grid_lines && (px == ix0 || px + 1 == ix1);
                    if is_border_x || is_border_y {
                        pixels[row_offset + px] = Color32::from_rgb(
                            (bg_rgb[0] / 2).max(12),
                            (bg_rgb[1] / 2).max(12),
                            (bg_rgb[2] / 2).max(14),
                        );
                    } else {
                        let rgba =
                            leaf_surface.shade_rgba(base_rgb, px as f64 + 0.5, py as f64 + 0.5, &params);
                        pixels[row_offset + px] =
                            Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
                    }
                }
            }
        }
    }

    ColorImage::new([PREVIEW_W, PREVIEW_H], pixels)
}

// ============================================================================
// Tab 3: Exclude Patterns
// ============================================================================

fn render_excludes_tab(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    state: &mut SettingsModalState,
    data: &mut SettingsData<'_>,
    actions: &mut SettingsActions,
) {
    let active_rules = ExcludeMatcher::from_patterns(data.exclude_patterns).len();
    tab_header(
        ui,
        palette,
        "Tarama Hariç Tutma Listesi",
        "Taramada atlanacak klasör adlarını, glob desenlerini veya tam yolları tanımlayın.",
    );

    // 1. Quick-Toggle Pattern Chips
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Yaygın Şablonlar")
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let badge_bg = if active_rules > 0 {
                    palette.accent_soft
                } else {
                    palette.bg_elevated
                };
                let badge_fg = if active_rules > 0 {
                    palette.accent
                } else {
                    palette.text_muted
                };
                egui::Frame::NONE
                    .fill(badge_bg)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if active_rules > 0 {
                            palette.accent
                        } else {
                            palette.border_subtle
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("{active_rules} aktif kural"))
                                .size(11.0)
                                .strong()
                                .color(badge_fg),
                        );
                    });
            });
        });

        ui.label(
            RichText::new("Tıklayarak hızlıca ekleyin veya kaldırın.")
                .size(11.5)
                .color(palette.text_secondary),
        );
        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            for pat in QUICK_EXCLUDES {
                let is_active = data
                    .exclude_patterns
                    .iter()
                    .any(|p| p.trim().eq_ignore_ascii_case(pat));
                let prefix = if is_active {
                    icons::CHECK_SIMPLE
                } else {
                    icons::PLUS
                };
                let fill = if is_active {
                    palette.accent_soft
                } else {
                    palette.bg_elevated
                };
                let stroke = if is_active {
                    palette.accent
                } else {
                    palette.border_subtle
                };
                let text_col = if is_active {
                    palette.accent
                } else {
                    palette.text_primary
                };
                let chip = egui::Button::new(
                    RichText::new(format!("{prefix} {pat}"))
                        .monospace()
                        .size(11.5)
                        .color(text_col),
                )
                .fill(fill)
                .stroke(Stroke::new(1.0_f32, stroke))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(0.0, 26.0));
                if ui.add(chip).clicked() {
                    if is_active {
                        remove_exclude_rule(data.exclude_text, data.exclude_patterns, pat);
                    } else {
                        add_exclude_rule(data.exclude_text, data.exclude_patterns, pat);
                    }
                    actions.changed = true;
                }
            }
        });
    });

    // 2. Quick Add Input + Active Rule Chips + Multi-line Editor
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Özel Kurallar")
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
            if !data.exclude_patterns.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let clear_btn = egui::Button::new(
                        RichText::new(format!("{} Tümünü Temizle", icons::TRASH))
                            .size(11.5)
                            .color(palette.danger),
                    )
                    .fill(palette.bg_elevated)
                    .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                    .corner_radius(CornerRadius::same(5))
                    .min_size(Vec2::new(0.0, 24.0));
                    if ui.add(clear_btn).clicked() {
                        data.exclude_text.clear();
                        data.exclude_patterns.clear();
                        actions.changed = true;
                    }
                });
            }
        });

        ui.add_space(4.0);

        // Single-line rule entry + Add button
        let add_btn_w = 72.0_f32;
        let input_w = (ui.available_width() - add_btn_w - 8.0).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let input_resp = ui.add_sized(
                Vec2::new(input_w, 28.0),
                egui::TextEdit::singleline(&mut state.new_rule_input)
                    .hint_text("Örn: *.log, build veya C:\\Windows\\WinSxS")
                    .font(egui::TextStyle::Monospace)
                    .align(Align2::LEFT_CENTER),
            );
            let enter_pressed =
                input_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let can_add = !state.new_rule_input.trim().is_empty();
            let add_btn = egui::Button::new(
                RichText::new(format!("{} Ekle", icons::PLUS))
                    .size(12.0)
                    .strong()
                    .color(if can_add {
                        Color32::WHITE
                    } else {
                        palette.text_muted
                    }),
            )
            .fill(if can_add {
                palette.accent
            } else {
                palette.bg_elevated
            })
            .stroke(Stroke::new(
                1.0_f32,
                if can_add {
                    palette.accent
                } else {
                    palette.border_subtle
                },
            ))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(add_btn_w, 28.0));

            if (ui.add_enabled(can_add, add_btn).clicked() || enter_pressed) && can_add {
                let candidate = state.new_rule_input.trim().to_string();
                add_exclude_rule(data.exclude_text, data.exclude_patterns, &candidate);
                state.new_rule_input.clear();
                actions.changed = true;
                input_resp.request_focus();
            }
        });

        // Removable chip list for currently active rules
        if !data.exclude_patterns.is_empty() {
            ui.add_space(6.0);
            let mut to_remove: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                for rule in data.exclude_patterns.iter() {
                    egui::Frame::NONE
                        .fill(palette.bg_elevated)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(7, 3))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(
                                    RichText::new(rule)
                                        .monospace()
                                        .size(11.5)
                                        .color(palette.text_primary),
                                );
                                let rm = egui::Button::new(
                                    RichText::new(icons::CLOSE)
                                        .size(10.0)
                                        .color(palette.text_muted),
                                )
                                .frame(false)
                                .min_size(Vec2::new(14.0, 14.0));
                                if ui.add(rm).on_hover_text("Kuralı kaldır").clicked() {
                                    to_remove = Some(rule.clone());
                                }
                            });
                        });
                }
            });
            if let Some(pat) = to_remove {
                remove_exclude_rule(data.exclude_text, data.exclude_patterns, &pat);
                actions.changed = true;
            }
        }

        ui.add_space(6.0);
        ui.label(
            RichText::new("Toplu Düzenleme (satır başına bir kural):")
                .size(11.5)
                .color(palette.text_secondary),
        );

        let edit_resp = ui.add(
            egui::TextEdit::multiline(data.exclude_text)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .code_editor()
                .hint_text("# Her satıra bir kural yazın\nnode_modules\n.git\ntarget\n*.tmp"),
        );
        if edit_resp.changed() {
            *data.exclude_patterns = parse_exclude_lines(data.exclude_text);
            actions.changed = true;
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(icons::tinted(icons::INFO, 13.0, palette.accent));
            ui.label(
                RichText::new(
                    "Kurallar sonraki taramalarda uygulanır. # ile başlayan satırlar yorum olarak yoksayılır.",
                )
                .size(11.5)
                .color(palette.text_secondary),
            );
        });
    });
}

// ============================================================================
// Tab 4: System & Keyboard Shortcuts
// ============================================================================

fn render_system_tab(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    state: &mut SettingsModalState,
    data: &mut SettingsData<'_>,
    actions: &mut SettingsActions,
) {
    tab_header(
        ui,
        palette,
        "Sistem & Kısayollar",
        "Yapılandırma dosyası konumu, klavye kısayolları ve uygulama bilgileri.",
    );

    // 0. Updates Card
    setting_card(ui, palette, |ui| {
        card_heading(
            ui,
            palette,
            "Güncellemeler",
            "Yeni sürümler GitHub Releases üzerinden denetlenir. Kurulum dosyası yalnızca siz indirmeyi seçince indirilir ve SHA-256 ile doğrulanır.",
        );
        ui.add_space(6.0);

        if toggle_row(
            ui,
            palette,
            "Başlangıçta güncellemeleri denetle",
            "Uygulama açıldığında arka planda yeni sürüm olup olmadığına bakar.",
            data.check_updates_on_startup,
        ) {
            actions.changed = true;
        }

        subtle_divider(ui, palette);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let checking = matches!(data.update_state, UpdateCheckState::Checking);
            let check_btn = egui::Button::new(
                RichText::new(format!("{} Şimdi Denetle", icons::REFRESH))
                    .size(12.0)
                    .color(palette.text_primary),
            )
            .fill(palette.bg_elevated)
            .stroke(Stroke::new(1.0_f32, palette.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 28.0));
            if ui.add_enabled(!checking, check_btn).clicked() {
                actions.check_updates_now = true;
            }

            let current = dmap_core::update::CURRENT_VERSION;
            let (text, color) = match data.update_state {
                UpdateCheckState::Idle => {
                    (format!("Kurulu sürüm: v{current}"), palette.text_secondary)
                }
                UpdateCheckState::Checking => {
                    ("Denetleniyor…".to_string(), palette.text_secondary)
                }
                UpdateCheckState::UpToDate { latest } => (
                    format!("{} Güncel (v{current}, son sürüm v{latest})", icons::CHECK),
                    palette.success,
                ),
                UpdateCheckState::Available(release) => (
                    format!(
                        "{} Yeni sürüm: v{} (kurulu: v{current})",
                        icons::INFO,
                        release.version
                    ),
                    palette.accent,
                ),
                UpdateCheckState::Failed(err) => (
                    format!("{} Denetlenemedi: {err}", icons::WARNING),
                    palette.danger,
                ),
            };
            ui.label(RichText::new(text).size(12.0).color(color));
        });
        if let InstallState::Failed(err) = &data.install_state {
            ui.label(
                RichText::new(format!("{} İndirme başarısız: {err}", icons::WARNING))
                    .size(12.0)
                    .color(palette.danger),
            );
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let UpdateCheckState::Available(release) = data.update_state {
                if data.can_self_update {
                    let action_btn = |label: String| {
                        egui::Button::new(
                            RichText::new(label)
                                .size(12.0)
                                .strong()
                                .color(palette.accent),
                        )
                        .fill(palette.bg_elevated)
                        .stroke(Stroke::new(1.0_f32, palette.accent))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 28.0))
                    };
                    match &data.install_state {
                        InstallState::Idle | InstallState::Failed(_) => {
                            let label = if matches!(data.install_state, InstallState::Failed(_)) {
                                format!("{} Tekrar indir", icons::REFRESH)
                            } else {
                                format!("{} İndir", icons::ARROW_RIGHT)
                            };
                            if ui.add(action_btn(label)).clicked() {
                                actions.start_update_download = true;
                            }
                        }
                        InstallState::Downloading { downloaded, total } => {
                            let fraction = if *total > 0 {
                                (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            ui.add(
                                egui::ProgressBar::new(fraction)
                                    .desired_width(140.0)
                                    .show_percentage(),
                            );
                        }
                        InstallState::Ready(_) => {
                            if ui
                                .add(action_btn(format!(
                                    "{} Güncelle ve yeniden başlat",
                                    icons::REFRESH
                                )))
                                .clicked()
                            {
                                actions.install_update = true;
                            }
                        }
                    }
                }
                let dl_btn = egui::Button::new(
                    RichText::new(format!("{} Sürüm sayfasını aç", icons::ARROW_RIGHT))
                        .size(12.0)
                        .strong()
                        .color(palette.accent),
                )
                .fill(palette.bg_elevated)
                .stroke(Stroke::new(1.0_f32, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(0.0, 28.0));
                if ui.add(dl_btn).clicked() {
                    actions.open_url = Some(release.html_url.clone());
                }
            }
            if ui
                .link(RichText::new("Tüm sürümler").size(11.5))
                .clicked()
            {
                actions.open_url = Some(dmap_core::update::releases_page_url());
            }
        });
    });

    // 1. Config File Card
    setting_card(ui, palette, |ui| {
        card_heading(
            ui,
            palette,
            "Yapılandırma Dosyası",
            "Tercihleriniz yerel JSON dosyasında saklanır.",
        );
        ui.add_space(6.0);

        if let Some(cfg_path) = AppSettings::config_path() {
            let path_str = cfg_path.display().to_string();
            egui::Frame::NONE
                .fill(palette.bg_surface)
                .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(&path_str)
                            .monospace()
                            .size(11.5)
                            .color(palette.text_primary),
                    );
                });

            ui.add_space(6.0);
            let recently_copied = state
                .copied_path_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
            if recently_copied {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let open_btn = egui::Button::new(
                    RichText::new(format!("{} Klasörde Göster", icons::FOLDER_OPEN))
                        .size(12.0)
                        .color(palette.text_primary),
                )
                .fill(palette.bg_elevated)
                .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(0.0, 28.0));
                if ui.add(open_btn).clicked() {
                    let target = if cfg_path.exists() {
                        cfg_path.as_path()
                    } else {
                        cfg_path.parent().unwrap_or(cfg_path.as_path())
                    };
                    match reveal_in_explorer(target) {
                        Ok(()) => state.reveal_error = None,
                        Err(err) => state.reveal_error = Some(err),
                    }
                }

                let copy_label = if recently_copied {
                    format!("{} Kopyalandı", icons::CHECK_SIMPLE)
                } else {
                    format!("{} Yolu Kopyala", icons::COPY)
                };
                let copy_btn = egui::Button::new(
                    RichText::new(copy_label)
                        .size(12.0)
                        .color(if recently_copied {
                            palette.success
                        } else {
                            palette.text_primary
                        }),
                )
                .fill(palette.bg_elevated)
                .stroke(Stroke::new(
                    1.0_f32,
                    if recently_copied {
                        palette.success
                    } else {
                        palette.border_subtle
                    },
                ))
                .corner_radius(CornerRadius::same(6))
                .min_size(Vec2::new(0.0, 28.0));
                if ui.add(copy_btn).clicked() {
                    copy_paths_to_clipboard(ui.ctx(), &[path_str]);
                    state.copied_path_at = Some(Instant::now());
                }
            });

            if let Some(err) = state.reveal_error.as_deref() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("{} {err}", icons::WARNING))
                        .size(11.5)
                        .color(palette.danger),
                );
            }
        } else {
            ui.label(
                RichText::new("Yapılandırma yolu bu ortamda belirlenemedi.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
        }
    });

    // 2. Keyboard Shortcuts Reference Card
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(icons::tinted(icons::KEYBOARD, 15.0, palette.accent));
            ui.label(
                RichText::new("Klavye Kısayolları")
                    .size(13.0)
                    .strong()
                    .color(palette.text_primary),
            );
        });
        ui.add_space(6.0);

        const SHORTCUTS: [(&str, &str); 8] = [
            ("Ctrl + F", "Dosya ve klasör arama kutusuna odaklan"),
            ("F5", "Seçili sürücü veya klasörü yeniden tara"),
            ("Ctrl + ,", "Ayarlar penceresini aç / kapat"),
            ("Ctrl + R", "Seçili klasörün alt ağacını hızlı yenile"),
            ("Ctrl + C", "Seçili öğelerin tam yolunu panoya kopyala"),
            ("Shift + Enter", "Seçili klasöre odaklan (Zoom-In)"),
            ("Alt + Enter", "Dosyanın Özellikler penceresini aç"),
            ("Delete / Shift+Del", "Geri Dönüşüm Kutusu'na taşı / kalıcı olarak sil"),
        ];

        egui::Grid::new("settings_shortcuts_grid")
            .num_columns(2)
            .spacing([14.0, 6.0])
            .min_col_width(142.0)
            .show(ui, |ui| {
                for (keys, desc) in SHORTCUTS {
                    egui::Frame::NONE
                        .fill(palette.bg_elevated)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(7, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(keys)
                                    .monospace()
                                    .size(11.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                        });
                    ui.label(
                        RichText::new(desc)
                            .size(12.0)
                            .color(palette.text_secondary),
                    );
                    ui.end_row();
                }
            });
    });

    // 3. About Card
    setting_card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new(format!("dmap v{}", env!("CARGO_PKG_VERSION")))
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new("Yüksek hızlı yerel Rust disk alanı analiz aracı")
                        .size(11.5)
                        .color(palette.text_secondary),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("NTFS $MFT · wgpu · Cushion Treemap")
                        .monospace()
                        .size(11.0)
                        .color(palette.text_muted),
                );
            });
        });
    });
}

// ============================================================================
// Reusable High-Craft Settings Primitives
// ============================================================================

fn tab_header(ui: &mut egui::Ui, palette: ThemePalette, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(
            RichText::new(title)
                .size(17.0)
                .strong()
                .color(palette.text_primary),
        );
        ui.label(
            RichText::new(subtitle)
                .size(12.0)
                .color(palette.text_secondary),
        );
    });
    ui.add_space(4.0);
}

fn setting_card(ui: &mut egui::Ui, palette: ThemePalette, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(palette.bg_canvas)
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
}

fn card_heading(ui: &mut egui::Ui, palette: ThemePalette, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.label(
            RichText::new(title)
                .size(13.0)
                .strong()
                .color(palette.text_primary),
        );
        ui.label(
            RichText::new(subtitle)
                .size(11.5)
                .color(palette.text_secondary),
        );
    });
}

fn subtle_divider(ui: &mut egui::Ui, palette: ThemePalette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, palette.border_subtle);
}

fn sidebar_nav_item(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    icon: &'static str,
    label: &str,
    selected: bool,
    badge: Option<usize>,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());

    let bg = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.row_hover
    } else {
        Color32::TRANSPARENT
    };
    let border = if selected {
        Stroke::new(1.0_f32, palette.accent)
    } else {
        Stroke::NONE
    };

    ui.painter()
        .rect(rect, CornerRadius::same(6), bg, border, StrokeKind::Inside);

    let icon_color = if selected {
        palette.accent
    } else if response.hovered() {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let text_color = if selected || response.hovered() {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    let icon_pos = Pos2::new(rect.left() + 18.0, rect.center().y);
    ui.painter().text(
        icon_pos,
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(15.0),
        icon_color,
    );

    let text_pos = Pos2::new(rect.left() + 34.0, rect.center().y);
    let font = FontId::proportional(12.5);
    ui.painter()
        .text(text_pos, Align2::LEFT_CENTER, label, font, text_color);

    if let Some(count) = badge {
        let badge_text = count.to_string();
        let pill_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 18.0, rect.center().y),
            Vec2::new(22.0, 17.0),
        );
        ui.painter()
            .rect_filled(pill_rect, CornerRadius::same(8), palette.accent);
        ui.painter().text(
            pill_rect.center(),
            Align2::CENTER_CENTER,
            badge_text,
            FontId::monospace(10.0),
            Color32::WHITE,
        );
    }

    response.clicked()
}

fn theme_option_card(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    width: f32,
    icon: &'static str,
    title: &str,
    desc: &str,
    selected: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 70.0), Sense::click());
    let bg = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.row_hover
    } else {
        palette.bg_surface
    };
    let border = if selected {
        Stroke::new(1.5_f32, palette.accent)
    } else if response.hovered() {
        Stroke::new(1.0_f32, palette.accent)
    } else {
        Stroke::new(1.0_f32, palette.border_subtle)
    };

    ui.painter()
        .rect(rect, CornerRadius::same(7), bg, border, StrokeKind::Inside);

    // Top row: icon + title + optional check indicator
    let icon_color = if selected {
        palette.accent
    } else {
        palette.text_secondary
    };
    ui.painter().text(
        Pos2::new(rect.left() + 20.0, rect.top() + 24.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(16.0),
        icon_color,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 34.0, rect.top() + 24.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        palette.text_primary,
    );
    if selected {
        ui.painter().text(
            Pos2::new(rect.right() - 16.0, rect.top() + 24.0),
            Align2::CENTER_CENTER,
            icons::CHECK,
            FontId::proportional(14.0),
            palette.accent,
        );
    }

    ui.painter().text(
        Pos2::new(rect.left() + 12.0, rect.top() + 48.0),
        Align2::LEFT_CENTER,
        desc,
        FontId::proportional(11.0),
        palette.text_secondary,
    );

    response.clicked()
}

fn radio_option_row(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    title: &str,
    desc: &str,
    sample_badge: Option<&str>,
    selected: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 42.0), Sense::click());

    let bg = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.row_hover
    } else {
        palette.bg_surface
    };
    let border = if selected {
        Stroke::new(1.0_f32, palette.accent)
    } else {
        Stroke::new(1.0_f32, palette.border_subtle)
    };

    ui.painter()
        .rect(rect, CornerRadius::same(6), bg, border, StrokeKind::Inside);

    // Crisp custom radio indicator
    let radio_center = Pos2::new(rect.left() + 18.0, rect.center().y);
    draw_radio_dot(ui.painter(), palette, radio_center, selected);

    // Primary + secondary text
    ui.painter().text(
        Pos2::new(rect.left() + 34.0, rect.top() + 13.5),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(12.5),
        palette.text_primary,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 34.0, rect.top() + 29.0),
        Align2::LEFT_CENTER,
        desc,
        FontId::proportional(11.0),
        palette.text_secondary,
    );

    // Right-aligned live sample value pill
    if let Some(sample) = sample_badge {
        let pill = Rect::from_center_size(
            Pos2::new(rect.right() - 44.0, rect.center().y),
            Vec2::new(72.0, 22.0),
        );
        ui.painter().rect(
            pill,
            CornerRadius::same(4),
            palette.bg_elevated,
            Stroke::new(1.0_f32, palette.border_subtle),
            StrokeKind::Inside,
        );
        ui.painter().text(
            pill.center(),
            Align2::CENTER_CENTER,
            sample,
            FontId::monospace(11.0),
            if selected {
                palette.accent
            } else {
                palette.text_primary
            },
        );
    }

    response.clicked()
}

fn palette_option_row(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    preset: TreemapPalettePreset,
    selected: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());

    let bg = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.row_hover
    } else {
        palette.bg_surface
    };
    let border = if selected {
        Stroke::new(1.0_f32, palette.accent)
    } else {
        Stroke::new(1.0_f32, palette.border_subtle)
    };
    ui.painter()
        .rect(rect, CornerRadius::same(6), bg, border, StrokeKind::Inside);

    let radio_center = Pos2::new(rect.left() + 18.0, rect.center().y);
    draw_radio_dot(ui.painter(), palette, radio_center, selected);

    ui.painter().text(
        Pos2::new(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        preset.label_tr(),
        FontId::proportional(12.5),
        palette.text_primary,
    );

    // Inline 8-color swatch strip right-aligned inside the row
    let swatch_w = 14.0_f32;
    let swatch_h = 14.0_f32;
    let gap = 4.0_f32;
    let total_swatches_w = SAMPLE_EXTS.len() as f32 * swatch_w + (SAMPLE_EXTS.len() - 1) as f32 * gap;
    let start_x = rect.right() - 12.0 - total_swatches_w;
    for (idx, ext) in SAMPLE_EXTS.iter().enumerate() {
        let [r, g, b] = extension_rgb_for_preset(*ext, preset);
        let x = start_x + idx as f32 * (swatch_w + gap);
        let srect = Rect::from_min_size(
            Pos2::new(x, rect.center().y - swatch_h * 0.5),
            Vec2::new(swatch_w, swatch_h),
        );
        ui.painter()
            .rect_filled(srect, CornerRadius::same(3), Color32::from_rgb(r, g, b));
    }

    response.clicked()
}

fn draw_radio_dot(
    painter: &egui::Painter,
    palette: ThemePalette,
    center: Pos2,
    selected: bool,
) {
    let stroke_color = if selected {
        palette.accent
    } else {
        palette.text_muted
    };
    painter.circle_stroke(center, 6.5, Stroke::new(1.5_f32, stroke_color));
    if selected {
        painter.circle_filled(center, 3.5, palette.accent);
    }
}

fn segmented_metric_toggle(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    current: SizeMetric,
) -> Option<SizeMetric> {
    let mut changed = None;
    egui::Frame::NONE
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (metric, label) in [
                    (SizeMetric::Allocated, "Diskteki"),
                    (SizeMetric::Logical, "Mantıksal"),
                ] {
                    let active = current == metric;
                    let btn = egui::Button::new(
                        RichText::new(label)
                            .size(12.0)
                            .color(if active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            }),
                    )
                    .fill(if active {
                        palette.accent_soft
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if active {
                        Stroke::new(1.0_f32, palette.accent)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(72.0, 24.0));
                    if ui.add(btn).clicked() && !active {
                        changed = Some(metric);
                    }
                }
            });
        });
    changed
}

fn toggle_row(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    title: &str,
    desc: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let switch_w = 42.0_f32;
        let text_w = (ui.available_width() - switch_w - 14.0).max(160.0);
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new(title)
                        .size(12.5)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new(desc)
                        .size(11.0)
                        .color(palette.text_secondary),
                );
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if toggle_switch(ui, palette, value) {
                changed = true;
            }
        });
    });
    changed
}

/// Crisp modern pill toggle switch with animated knob transition.
fn toggle_switch(ui: &mut egui::Ui, palette: ThemePalette, on: &mut bool) -> bool {
    let desired_size = Vec2::new(38.0, 20.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
    let radius = rect.height() * 0.5;
    let track_fill = if *on {
        palette.accent
    } else if response.hovered() {
        palette.row_hover
    } else {
        palette.bg_elevated
    };
    let track_stroke = if *on || response.hovered() {
        Stroke::new(1.0_f32, palette.accent)
    } else {
        Stroke::new(1.0_f32, palette.border_subtle)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(radius as u8),
        track_fill,
        track_stroke,
        StrokeKind::Inside,
    );

    let knob_r = radius - 3.0;
    let cx = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
    let knob_color = if *on {
        Color32::WHITE
    } else {
        palette.text_secondary
    };
    ui.painter()
        .circle_filled(Pos2::new(cx, rect.center().y), knob_r, knob_color);

    response.changed()
}

fn slider_label(ui: &mut egui::Ui, palette: ThemePalette, title: &str, tooltip: &str) {
    ui.label(RichText::new(title).size(12.0).color(palette.text_primary))
        .on_hover_text(tooltip);
}

// ============================================================================
// Exclude Rule Helpers
// ============================================================================

pub fn parse_exclude_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

fn add_exclude_rule(text: &mut String, patterns: &mut Vec<String>, rule: &str) {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return;
    }
    let already = patterns
        .iter()
        .any(|p| p.trim().eq_ignore_ascii_case(trimmed));
    if !already {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(trimmed);
        *patterns = parse_exclude_lines(text);
    }
}

fn remove_exclude_rule(text: &mut String, patterns: &mut Vec<String>, rule: &str) {
    let target = rule.trim();
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().eq_ignore_ascii_case(target))
        .collect();
    *text = kept.join("\n");
    *patterns = parse_exclude_lines(text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_exclude_rules_cleanly() {
        let mut text = String::new();
        let mut patterns = Vec::new();
        add_exclude_rule(&mut text, &mut patterns, "node_modules");
        add_exclude_rule(&mut text, &mut patterns, "*.tmp");
        add_exclude_rule(&mut text, &mut patterns, "NODE_MODULES"); // duplicate ignored
        assert_eq!(patterns, vec!["node_modules", "*.tmp"]);

        remove_exclude_rule(&mut text, &mut patterns, "node_modules");
        assert_eq!(patterns, vec!["*.tmp"]);
        assert_eq!(text, "*.tmp");
    }
}
