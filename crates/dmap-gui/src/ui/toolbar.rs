//! Top toolbar (drive/folder picker, Scan/Stop/Refresh, Size mode, Zoom, View/Space options,
//! Search box + Mode + Filter toggle), collapsible Advanced Search Filter Bar, and optional UAC
//! elevation banner for NTFS drives.

use std::time::{SystemTime, UNIX_EPOCH};

use dmap_core::{
    MftEligibility, NodeKindFilter, SearchFilter, SearchMode, SizeMetric, VolumeInfo,
    parse_date_utc, parse_extensions_input, parse_size_input, update::ReleaseInfo,
};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Margin, PopupCloseBehavior, RichText, Stroke, Vec2,
    containers::menu::{MenuButton, MenuConfig},
};

use crate::colors::{ThemeMode, ThemePalette};
use crate::format::format_bytes;
use crate::icons;
use crate::update_checker::InstallState;

/// Relative or custom last-modified date range presets for search filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DatePreset {
    #[default]
    Any,
    Last24Hours,
    Last7Days,
    Last30Days,
    LastYear,
    OlderThanYear,
    Custom,
}

impl DatePreset {
    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Any => "Tüm Tarihler",
            Self::Last24Hours => "Son 24 saat",
            Self::Last7Days => "Son 7 gün",
            Self::Last30Days => "Son 30 gün",
            Self::LastYear => "Son 1 yıl",
            Self::OlderThanYear => "1 yıldan eski",
            Self::Custom => "Özel Tarih...",
        }
    }

    pub const ALL: [Self; 7] = [
        Self::Any,
        Self::Last24Hours,
        Self::Last7Days,
        Self::Last30Days,
        Self::LastYear,
        Self::OlderThanYear,
        Self::Custom,
    ];
}

/// Persistent UI form state for the instant search bar and collapsible multi-criteria filter panel.
#[derive(Debug, Clone, Default)]
pub struct SearchBarState {
    pub query: String,
    pub mode: SearchMode,
    pub kind: NodeKindFilter,
    pub match_full_path: bool,
    pub min_size_text: String,
    pub max_size_text: String,
    pub extensions_text: String,
    pub date_preset: DatePreset,
    pub date_from_text: String,
    pub date_to_text: String,
    pub filters_open: bool,
    pub parse_error: Option<String>,
    pub request_focus: bool,
}

impl SearchBarState {
    /// Clears all search text and structured filters.
    pub fn clear_all(&mut self) {
        self.query.clear();
        self.clear_filters();
    }

    /// Resets only the structured filters (kind, size, extension, date, full path, mode),
    /// keeping the typed search text.
    pub fn clear_filters(&mut self) {
        self.mode = SearchMode::Substring;
        self.kind = NodeKindFilter::All;
        self.match_full_path = false;
        self.min_size_text.clear();
        self.max_size_text.clear();
        self.extensions_text.clear();
        self.date_preset = DatePreset::Any;
        self.date_from_text.clear();
        self.date_to_text.clear();
        self.parse_error = None;
    }

    /// Returns the number of active structured filters (excluding the primary text box).
    pub fn active_filter_badge_count(&self) -> usize {
        let mut count = 0;
        if self.kind != NodeKindFilter::All {
            count += 1;
        }
        if !self.min_size_text.trim().is_empty() || !self.max_size_text.trim().is_empty() {
            count += 1;
        }
        if !self.extensions_text.trim().is_empty() {
            count += 1;
        }
        if self.date_preset != DatePreset::Any {
            count += 1;
        }
        if self.match_full_path {
            count += 1;
        }
        count
    }

    /// Returns `true` if any search text or structured filter is populated.
    pub fn is_any_active(&self) -> bool {
        !self.query.trim().is_empty() || self.active_filter_badge_count() > 0
    }

    /// Compiles the current UI form values into a [`SearchFilter`], updating `self.parse_error`.
    pub fn build_filter(&mut self, size_metric: SizeMetric) -> Option<SearchFilter> {
        self.parse_error = None;

        let min_size = match parse_size_input(&self.min_size_text) {
            Ok(v) => v,
            Err(e) => {
                self.parse_error = Some(e);
                return None;
            }
        };
        let max_size = match parse_size_input(&self.max_size_text) {
            Ok(v) => v,
            Err(e) => {
                self.parse_error = Some(e);
                return None;
            }
        };
        if let (Some(lo), Some(hi)) = (min_size, max_size)
            && lo > hi
        {
            self.parse_error = Some("Min boyut, maks boyuttan büyük olamaz.".to_string());
            return None;
        }

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let (mtime_min, mtime_max) = match self.date_preset {
            DatePreset::Any => (None, None),
            DatePreset::Last24Hours => (Some(now_secs - 86_400), None),
            DatePreset::Last7Days => (Some(now_secs - 7 * 86_400), None),
            DatePreset::Last30Days => (Some(now_secs - 30 * 86_400), None),
            DatePreset::LastYear => (Some(now_secs - 365 * 86_400), None),
            DatePreset::OlderThanYear => (None, Some(now_secs - 365 * 86_400)),
            DatePreset::Custom => {
                let from = match parse_date_utc(&self.date_from_text, false) {
                    Ok(v) => v,
                    Err(e) => {
                        self.parse_error = Some(e);
                        return None;
                    }
                };
                let to = match parse_date_utc(&self.date_to_text, true) {
                    Ok(v) => v,
                    Err(e) => {
                        self.parse_error = Some(e);
                        return None;
                    }
                };
                if let (Some(lo), Some(hi)) = (from, to)
                    && lo > hi
                {
                    self.parse_error =
                        Some("Başlangıç tarihi bitiş tarihinden sonra olamaz.".to_string());
                    return None;
                }
                (from, to)
            }
        };

        Some(SearchFilter {
            query: self.query.clone(),
            mode: self.mode,
            match_full_path: self.match_full_path,
            kind: self.kind,
            min_size,
            max_size,
            size_metric,
            extensions: parse_extensions_input(&self.extensions_text),
            mtime_min,
            mtime_max,
            include_virtual: false,
        })
    }
}

/// Commands emitted by the toolbar, filter bar, and UAC banner back to `DmapApp`.
#[derive(Debug, Default)]
pub struct ToolbarActions {
    pub start_scan: bool,
    pub stop_scan: bool,
    pub refresh_volumes: bool,
    pub pick_folder: bool,
    pub selected_volume_idx: Option<usize>,
    pub size_metric_changed: Option<SizeMetric>,
    pub toggle_theme: bool,
    pub relaunch_elevated: bool,
    pub dismiss_uac_banner: bool,
    pub search_changed_debounced: bool,
    pub search_changed_immediate: bool,
    pub clear_search: bool,
    pub space_nodes_toggled: bool,
    pub export_csv: bool,
    pub export_json: bool,
    pub save_snapshot: bool,
    pub open_snapshot: bool,
    pub open_diff: bool,
    pub open_settings: bool,
    pub open_update_page: Option<String>,
    pub dismiss_update_banner: bool,
    pub skip_update_version: Option<String>,
    pub start_update_download: bool,
    pub install_update: bool,
}

const TOOLBAR_H: f32 = 28.0;
const FILTER_BAR_H: f32 = 26.0;
const BANNER_H: f32 = 26.0;
const CTRL_RADIUS: u8 = 5;

#[allow(clippy::too_many_arguments)]
pub fn show_toolbar(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    theme_mode: ThemeMode,
    volumes: &[VolumeInfo],
    target_path: &str,
    is_scanning: bool,
    is_cancelling: bool,
    is_elevated: bool,
    size_metric: SizeMetric,
    search_state: &mut SearchBarState,
    has_scan_result: bool,
    can_show_space_nodes: bool,
    show_free_space: &mut bool,
    show_unknown_space: &mut bool,
) -> (ToolbarActions, bool) {
    let mut actions = ToolbarActions::default();
    let mut search_focused = false;

    egui::Panel::top("dmap_toolbar")
        .frame(
            egui::Frame::NONE
                .fill(palette.bg_surface)
                .inner_margin(Margin::symmetric(10, 7))
                .stroke(Stroke::new(1.0_f32, palette.border_subtle)),
        )
        .show(ui, |ui| {
            // Lock every toolbar control to the exact same row height and vertical centerline.
            let toolbar_total_w = ui.available_width();
            ui.spacing_mut().interact_size.y = TOOLBAR_H;
            ui.spacing_mut().button_padding = Vec2::new(7.0, 0.0);
            ui.spacing_mut().item_spacing = Vec2::new(5.0, 0.0);

            ui.allocate_ui_with_layout(
                Vec2::new(toolbar_total_w, TOOLBAR_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(TOOLBAR_H);

                    // App brand mark
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(icons::tinted_fill(icons::TREEMAP, 16.0, palette.accent));
                        ui.label(
                            RichText::new("dmap")
                                .strong()
                                .size(15.0)
                                .color(palette.accent),
                        );
                    });
                    ui.separator();

                    // Drive selector ComboBox (pure drive list; refresh & folder picker live directly outside)
                    let combo_w = (toolbar_total_w - 1145.0).clamp(185.0, 215.0);
                    let current_combo_label = combo_label_for_target(target_path, volumes);
                    egui::ComboBox::from_id_salt("drive_selector")
                        .selected_text(
                            RichText::new(format!("{}  {current_combo_label}", icons::DRIVE))
                                .size(12.0),
                        )
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            ui.spacing_mut().interact_size.y = 24.0;
                            ui.spacing_mut().button_padding = Vec2::new(8.0, 3.0);
                            if volumes.is_empty() {
                                ui.label(
                                    RichText::new("Sürücü bulunamadı")
                                        .size(12.0)
                                        .color(palette.text_muted),
                                );
                            } else {
                                for (idx, vol) in volumes.iter().enumerate() {
                                    let label = format_volume_option(vol);
                                    let selected = paths_equal_ignore_case(
                                        target_path,
                                        &vol.mount_point.to_string_lossy(),
                                    );
                                    if ui
                                        .selectable_label(
                                            selected,
                                            (
                                                icons::tinted(
                                                    icons::DRIVE,
                                                    13.0,
                                                    palette.text_secondary,
                                                ),
                                                RichText::new(label).size(12.0),
                                            ),
                                        )
                                        .clicked()
                                    {
                                        actions.selected_volume_idx = Some(idx);
                                    }
                                }
                            }
                        });

                    // Refresh drives button (right beside the drive selector)
                    if ui
                        .add(
                            egui::Button::new(icons::regular(icons::REFRESH, 14.0))
                                .corner_radius(CornerRadius::same(CTRL_RADIUS))
                                .min_size(Vec2::new(TOOLBAR_H, TOOLBAR_H)),
                        )
                        .on_hover_text("Sürücü listesini yenile (takılan/çıkarılan diskleri güncelle)")
                        .clicked()
                    {
                        actions.refresh_volumes = true;
                    }

                    // Browse folder button
                    if ui
                        .add_enabled(
                            !is_scanning,
                            egui::Button::new((
                                icons::tinted(icons::FOLDER_OPEN, 14.0, palette.folder_icon),
                                RichText::new("Klasör Seç").size(12.5),
                            ))
                            .corner_radius(CornerRadius::same(CTRL_RADIUS))
                            .min_size(Vec2::new(0.0, TOOLBAR_H)),
                        )
                        .on_hover_text("Taramak için bir klasör seç")
                        .clicked()
                    {
                        actions.pick_folder = true;
                    }

                    // Primary Scan / Stop action button (solid Fill Play / Stop icon)
                    if is_scanning {
                        let stop_btn = if is_cancelling {
                            egui::Button::new(
                                RichText::new("Durduruluyor...")
                                    .strong()
                                    .size(12.5)
                                    .color(Color32::WHITE),
                            )
                        } else {
                            egui::Button::new((
                                icons::tinted_fill(icons::STOP, 13.0, Color32::WHITE),
                                RichText::new("Durdur")
                                    .strong()
                                    .size(12.5)
                                    .color(Color32::WHITE),
                            ))
                        }
                        .fill(palette.danger)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(CTRL_RADIUS))
                        .min_size(Vec2::new(78.0, TOOLBAR_H));
                        if ui.add_enabled(!is_cancelling, stop_btn).clicked() {
                            actions.stop_scan = true;
                        }
                    } else {
                        let scan_btn = egui::Button::new((
                            icons::tinted_fill(icons::PLAY, 13.0, Color32::WHITE),
                            RichText::new("Tara")
                                .strong()
                                .size(12.5)
                                .color(Color32::WHITE),
                        ))
                        .fill(palette.accent)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(CTRL_RADIUS))
                        .min_size(Vec2::new(72.0, TOOLBAR_H));
                        if ui
                            .add_enabled(!target_path.trim().is_empty(), scan_btn)
                            .on_hover_text("Seçili sürücü veya klasörü tara / yeniden tara (F5)")
                            .clicked()
                        {
                            actions.start_scan = true;
                        }
                    }

                    ui.separator();

                    // Size Metric segmented control: one framed group so the two options read as a
                    // single either/or switch instead of two unrelated buttons.
                    ui.label(
                        RichText::new("Boyut")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                    let alloc_selected = size_metric == SizeMetric::Allocated;
                    egui::Frame::NONE
                        .fill(palette.bg_elevated)
                        .stroke(Stroke::new(1.0_f32, palette.border_subtle))
                        .corner_radius(CornerRadius::same(CTRL_RADIUS + 1))
                        .inner_margin(Margin::same(2))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            ui.spacing_mut().interact_size.y = TOOLBAR_H - 4.0;
                            if toolbar_segment_btn(
                                ui,
                                palette,
                                alloc_selected,
                                "Diskteki",
                                "Diskte gerçekten kaplanan alan (Allocated Size)",
                            ) && !alloc_selected
                            {
                                actions.size_metric_changed = Some(SizeMetric::Allocated);
                            }
                            if toolbar_segment_btn(
                                ui,
                                palette,
                                !alloc_selected,
                                "Mantıksal",
                                "Dosyaların mantıksal boyutu (Logical Size)",
                            ) && alloc_selected
                            {
                                actions.size_metric_changed = Some(SizeMetric::Logical);
                            }
                        });

                    // File / Export / Snapshot / Diff dropdown menu
                    ui.separator();
                    MenuButton::new((
                        RichText::new("Dosya").size(12.5),
                        icons::tinted(icons::DROPDOWN, 11.0, palette.text_muted),
                    ))
                    .ui(ui, |ui| {
                        ui.set_min_width(255.0);
                        ui.spacing_mut().interact_size.y = 26.0;
                        ui.spacing_mut().button_padding = Vec2::new(8.0, 4.0);
                        if ui
                            .add_enabled(
                                has_scan_result,
                                egui::Button::new((
                                    icons::tinted(icons::FLOPPY_DISK, 14.0, palette.accent),
                                    RichText::new("Snapshot Kaydet (.dmap)...").size(12.5),
                                )),
                            )
                            .clicked()
                        {
                            actions.save_snapshot = true;
                            ui.close();
                        }
                        if ui
                            .button((
                                icons::tinted(icons::FOLDER_OPEN, 14.0, palette.folder_icon),
                                RichText::new("Snapshot Aç (.dmap)...").size(12.5),
                            ))
                            .clicked()
                        {
                            actions.open_snapshot = true;
                            ui.close();
                        }
                        if ui
                            .button((
                                icons::tinted(icons::GIT_DIFF, 14.0, palette.accent),
                                RichText::new("Snapshot Karşılaştır (Diff)...").size(12.5),
                            ))
                            .clicked()
                        {
                            actions.open_diff = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                has_scan_result,
                                egui::Button::new((
                                    icons::tinted(icons::FILE_CSV, 14.0, palette.success),
                                    RichText::new("CSV Olarak Dışa Aktar...").size(12.5),
                                )),
                            )
                            .clicked()
                        {
                            actions.export_csv = true;
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                has_scan_result,
                                egui::Button::new((
                                    icons::tinted(icons::FILE_CODE, 14.0, palette.accent),
                                    RichText::new("JSON Olarak Dışa Aktar...").size(12.5),
                                )),
                            )
                            .clicked()
                        {
                            actions.export_json = true;
                            ui.close();
                        }
                    });

                    // View & Space Options dropdown menu (keeps open when toggling checkboxes)
                    MenuButton::new((
                        RichText::new("Görünüm").size(12.5),
                        icons::tinted(icons::DROPDOWN, 11.0, palette.text_muted),
                    ))
                    .config(
                        MenuConfig::new()
                            .close_behavior(PopupCloseBehavior::CloseOnClickOutside),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(285.0);
                        ui.spacing_mut().interact_size.y = 24.0;
                        ui.spacing_mut().button_padding = Vec2::new(8.0, 4.0);
                        ui.label(
                            RichText::new("Özel Sürücü Alanları")
                                .strong()
                                .size(12.0)
                                .color(palette.text_secondary),
                        );
                        let space_tip = if can_show_space_nodes || !has_scan_result {
                            "Tam sürücü (kök dizin) taramalarında anlık olarak ağaçta ve Treemap'te gösterilir."
                        } else {
                            "Yalnızca tam sürücü (kök dizin) taramalarında etkinleşir (klasör taramasında uygulanmaz)."
                        };
                        if ui
                            .checkbox(show_free_space, "Boş Alanı Göster ([Free Space])")
                            .on_hover_text(space_tip)
                            .changed()
                        {
                            actions.space_nodes_toggled = true;
                        }
                        if ui
                            .checkbox(
                                show_unknown_space,
                                "Bilinmeyen / Sistem Ayrılmış Alanını Göster",
                            )
                            .on_hover_text(
                                "OS toplam kullanılan alanı ile taranan dosyalar arasındaki farkı (VSS / Shadow Copy, $MFT, pagefile/hiberfil, erişilemeyen klasörler) gösterir.",
                            )
                            .changed()
                        {
                            actions.space_nodes_toggled = true;
                        }
                    });

                    // Right-aligned controls: Settings, Theme toggle, Admin badge, Filters toggle, Search box
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.set_height(TOOLBAR_H);

                        if ui
                            .add(
                                egui::Button::new(icons::regular(icons::SETTINGS, 15.0))
                                    .corner_radius(CornerRadius::same(CTRL_RADIUS))
                                    .min_size(Vec2::new(TOOLBAR_H, TOOLBAR_H)),
                            )
                            .on_hover_text("Ayarlar (Tema, Boyut Birimi, Palet, Hariç Tutma)")
                            .clicked()
                        {
                            actions.open_settings = true;
                        }

                        let (theme_icon, theme_tip) = match theme_mode {
                            ThemeMode::System => (
                                icons::regular(icons::THEME_SYSTEM, 15.0),
                                "Tema: Sistem (tıklayarak Koyu/Açık/Sistem değiştir)",
                            ),
                            ThemeMode::Dark => (
                                icons::tinted_fill(icons::THEME_DARK, 15.0, palette.folder_icon),
                                "Tema: Koyu (tıklayarak değiştir)",
                            ),
                            ThemeMode::Light => (
                                icons::tinted_fill(icons::THEME_LIGHT, 15.0, palette.accent),
                                "Tema: Açık (tıklayarak değiştir)",
                            ),
                        };
                        if ui
                            .add(
                                egui::Button::new(theme_icon)
                                    .corner_radius(CornerRadius::same(CTRL_RADIUS))
                                    .min_size(Vec2::new(TOOLBAR_H, TOOLBAR_H)),
                            )
                            .on_hover_text(theme_tip)
                            .clicked()
                        {
                            actions.toggle_theme = true;
                        }

                        // Compact elevation status badge (same height as buttons)
                        let (badge_icon, badge_label, badge_fg, badge_bg, badge_tip) =
                            if is_elevated {
                                (
                                    icons::tinted_fill(icons::SHIELD_CHECK, 13.0, palette.success),
                                    "$MFT",
                                    palette.success,
                                    Color32::from_rgba_unmultiplied(
                                        palette.success.r(),
                                        palette.success.g(),
                                        palette.success.b(),
                                        26,
                                    ),
                                    "Yönetici yetkisi aktif — NTFS sürücülerde ham $MFT yüksek hızda okunur.",
                                )
                            } else {
                                (
                                    icons::tinted(icons::SHIELD, 13.0, palette.text_secondary),
                                    "Standart",
                                    palette.text_secondary,
                                    palette.bg_elevated,
                                    "Standart kullanıcı modu — Paralel Fallback tarayıcı kullanılır.",
                                )
                            };
                        egui::Frame::NONE
                            .fill(badge_bg)
                            .stroke(Stroke::new(1.0_f32, badge_fg.linear_multiply(0.45)))
                            .corner_radius(CornerRadius::same(CTRL_RADIUS))
                            .inner_margin(Margin::symmetric(8, 0))
                            .show(ui, |ui| {
                                ui.set_height(TOOLBAR_H - 2.0);
                                ui.horizontal_centered(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    ui.label(badge_icon).on_hover_text(badge_tip);
                                    ui.label(RichText::new(badge_label).size(12.0).color(badge_fg))
                                        .on_hover_text(badge_tip);
                                });
                            });

                        // Advanced Filters toggle button
                        let filter_count = search_state.active_filter_badge_count();
                        let filter_btn_active = search_state.filters_open
                            || filter_count > 0
                            || search_state.mode != SearchMode::Substring;
                        let filter_label = if filter_count > 0 {
                            format!("Filtre ({filter_count})")
                        } else {
                            "Filtre".to_string()
                        };
                        let filter_icon = if filter_btn_active {
                            icons::tinted_fill(icons::FILTER, 13.0, palette.accent)
                        } else {
                            icons::tinted(icons::FILTER, 13.0, palette.text_secondary)
                        };
                        let filter_btn = egui::Button::new((
                            filter_icon,
                            RichText::new(filter_label).size(12.0).color(if filter_btn_active {
                                palette.accent
                            } else {
                                palette.text_primary
                            }),
                        ))
                        .fill(if filter_btn_active {
                            palette.accent_soft
                        } else {
                            palette.bg_elevated
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if filter_btn_active {
                                palette.accent.linear_multiply(0.7)
                            } else {
                                palette.border_subtle
                            },
                        ))
                        .corner_radius(CornerRadius::same(CTRL_RADIUS))
                        .min_size(Vec2::new(0.0, TOOLBAR_H));
                        if ui
                            .add(filter_btn)
                            .on_hover_text(
                                "Boyut, uzantı, tür, tarih ve kip filtrelerini aç/kapat",
                            )
                            .clicked()
                        {
                            search_state.filters_open = !search_state.filters_open;
                        }

                        // Clear search button (single place to reset query + filters)
                        if search_state.is_any_active()
                            && ui
                                .add(
                                    egui::Button::new(icons::regular(icons::CLOSE, 13.0))
                                        .corner_radius(CornerRadius::same(CTRL_RADIUS))
                                        .min_size(Vec2::new(TOOLBAR_H, TOOLBAR_H)),
                                )
                                .on_hover_text("Aramayı ve tüm filtreleri temizle")
                                .clicked()
                        {
                            search_state.clear_all();
                            actions.clear_search = true;
                        }

                        // Instant search input (Ctrl+F focuses). The search mode is picked in the
                        // filter bar; the hint text tells which mode is active.
                        let hint = match search_state.mode {
                            SearchMode::Substring => "Dosya veya klasör ara (Ctrl+F)",
                            SearchMode::Wildcard => "Glob ara: *.log, node_*",
                            SearchMode::Regex => "Regex ara: \\.mp4$",
                        };
                        let search_w = (ui.available_width() - 8.0).clamp(120.0, 240.0);
                        let search_edit = egui::TextEdit::singleline(&mut search_state.query)
                            .hint_text(hint)
                            .align(egui::Align2::LEFT_CENTER)
                            .min_size(Vec2::new(search_w, TOOLBAR_H))
                            .desired_width(search_w);
                        let resp = ui.add(search_edit).on_hover_text(
                            "Arama kipini (Alt Dize / Glob / Regex) 'Filtre' panelinden değiştirebilirsiniz.",
                        );
                        if search_state.request_focus {
                            search_state.request_focus = false;
                            resp.request_focus();
                        }
                        search_focused = resp.has_focus();
                        if resp.changed() {
                            actions.search_changed_debounced = true;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            actions.search_changed_immediate = true;
                        }
                    });
                },
            );
        });

    (actions, search_focused)
}

fn toolbar_segment_btn(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    selected: bool,
    label: &str,
    tooltip: &str,
) -> bool {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.5)
            .color(if selected {
                palette.accent
            } else {
                palette.text_secondary
            }),
    )
    .fill(if selected {
        palette.accent_soft
    } else {
        Color32::TRANSPARENT
    })
    .stroke(Stroke::new(
        1.0_f32,
        if selected {
            palette.accent.linear_multiply(0.55)
        } else {
            Color32::TRANSPARENT
        },
    ))
    .corner_radius(CornerRadius::same(CTRL_RADIUS))
    .min_size(Vec2::new(0.0, TOOLBAR_H));
    ui.add(btn).on_hover_text(tooltip).clicked()
}

/// Renders the collapsible multi-criteria Search Filter Bar directly below the toolbar.
///
/// Returns `true` if any text input inside the filter bar currently holds keyboard focus.
pub fn show_search_filter_bar(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    state: &mut SearchBarState,
    actions: &mut ToolbarActions,
) -> bool {
    if !state.filters_open {
        return false;
    }

    let mut any_focused = false;

    egui::Panel::top("dmap_search_filter_bar")
        .frame(
            egui::Frame::NONE
                .fill(palette.bg_elevated)
                .inner_margin(Margin::symmetric(10, 6))
                .stroke(Stroke::new(1.0_f32, palette.border_subtle)),
        )
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = FILTER_BAR_H;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);

                // Mode selector
                ui.label(RichText::new("Arama kipi:").size(11.5).color(palette.text_secondary));
                for mode in [
                    SearchMode::Substring,
                    SearchMode::Wildcard,
                    SearchMode::Regex,
                ] {
                    if ui
                        .selectable_label(state.mode == mode, RichText::new(mode.label_tr()).size(11.5))
                        .clicked()
                        && state.mode != mode
                    {
                        state.mode = mode;
                        actions.search_changed_immediate = true;
                    }
                }

                ui.separator();

                // Node kind filter
                ui.label(RichText::new("Tür:").size(11.5).color(palette.text_secondary));
                for kind in [
                    NodeKindFilter::All,
                    NodeKindFilter::FilesOnly,
                    NodeKindFilter::DirsOnly,
                ] {
                    if ui
                        .selectable_label(state.kind == kind, RichText::new(kind.label_tr()).size(11.5))
                        .clicked()
                        && state.kind != kind
                    {
                        state.kind = kind;
                        actions.search_changed_immediate = true;
                    }
                }

                ui.separator();

                // Min / Max size
                ui.label(RichText::new("Min:").size(11.5).color(palette.text_secondary));
                let r_min = ui.add(
                    egui::TextEdit::singleline(&mut state.min_size_text)
                        .hint_text("ör. 100 MB")
                        .desired_width(78.0),
                );
                any_focused |= r_min.has_focus();
                if r_min.changed() {
                    actions.search_changed_debounced = true;
                }
                if r_min.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    actions.search_changed_immediate = true;
                }

                ui.label(RichText::new("Maks:").size(11.5).color(palette.text_secondary));
                let r_max = ui.add(
                    egui::TextEdit::singleline(&mut state.max_size_text)
                        .hint_text("ör. 10 GB")
                        .desired_width(78.0),
                );
                any_focused |= r_max.has_focus();
                if r_max.changed() {
                    actions.search_changed_debounced = true;
                }
                if r_max.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    actions.search_changed_immediate = true;
                }

                ui.separator();

                // Extension filter
                ui.label(RichText::new("Uzantı:").size(11.5).color(palette.text_secondary));
                let r_ext = ui.add(
                    egui::TextEdit::singleline(&mut state.extensions_text)
                        .hint_text("mp4, iso, log")
                        .desired_width(105.0),
                );
                any_focused |= r_ext.has_focus();
                if r_ext.changed() {
                    actions.search_changed_debounced = true;
                }
                if r_ext.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    actions.search_changed_immediate = true;
                }

                ui.separator();

                // Date range preset + custom inputs
                ui.label(RichText::new("Tarih:").size(11.5).color(palette.text_secondary));
                egui::ComboBox::from_id_salt("search_date_preset")
                    .selected_text(RichText::new(state.date_preset.label_tr()).size(11.5))
                    .width(108.0)
                    .show_ui(ui, |ui| {
                        for preset in DatePreset::ALL {
                            if ui
                                .selectable_label(state.date_preset == preset, preset.label_tr())
                                .clicked()
                                && state.date_preset != preset
                            {
                                state.date_preset = preset;
                                actions.search_changed_immediate = true;
                            }
                        }
                    });

                if state.date_preset == DatePreset::Custom {
                    let r_from = ui.add(
                        egui::TextEdit::singleline(&mut state.date_from_text)
                            .hint_text("YYYY-AA-GG")
                            .desired_width(86.0),
                    );
                    any_focused |= r_from.has_focus();
                    if r_from.changed() {
                        actions.search_changed_debounced = true;
                    }
                    ui.label(RichText::new("–").color(palette.text_muted));
                    let r_to = ui.add(
                        egui::TextEdit::singleline(&mut state.date_to_text)
                            .hint_text("YYYY-AA-GG")
                            .desired_width(86.0),
                    );
                    any_focused |= r_to.has_focus();
                    if r_to.changed() {
                        actions.search_changed_debounced = true;
                    }
                }

                ui.separator();

                if ui
                    .checkbox(&mut state.match_full_path, "Tam yolda")
                    .on_hover_text("Yalnızca dosya adı yerine tüm klasör yolunda eşleştir")
                    .changed()
                {
                    actions.search_changed_immediate = true;
                }

                if (state.active_filter_badge_count() > 0 || state.mode != SearchMode::Substring)
                    && ui
                        .small_button(format!("{} Filtreleri Sıfırla", icons::CLOSE))
                        .on_hover_text("Filtreleri varsayılana döndür (arama metni korunur)")
                        .clicked()
                {
                    state.clear_filters();
                    if state.is_any_active() {
                        actions.search_changed_immediate = true;
                    } else {
                        actions.clear_search = true;
                    }
                }

                if let Some(err) = state.parse_error.as_deref() {
                    ui.label(
                        RichText::new(format!("{} {err}", icons::WARNING))
                            .size(11.0)
                            .color(palette.danger),
                    );
                }
            });
        });

    any_focused
}

/// Shows the non-intrusive UAC elevation info strip when running unprivileged on an NTFS target.
pub fn show_uac_banner(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    target_volume: Option<&VolumeInfo>,
    is_elevated: bool,
    dismissed: bool,
    elevation_error: Option<&str>,
    actions: &mut ToolbarActions,
) {
    if is_elevated || dismissed {
        return;
    }

    let needs_elevation = target_volume
        .is_some_and(|v| v.mft_eligibility == MftEligibility::RequiresElevation);
    if !needs_elevation && elevation_error.is_none() {
        return;
    }

    egui::Panel::top("dmap_uac_banner")
        .frame(
            egui::Frame::NONE
                .fill(palette.warning_bg)
                .inner_margin(Margin::symmetric(12, 5))
                .stroke(Stroke::new(1.0_f32, palette.warning_border)),
        )
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = BANNER_H;
            ui.spacing_mut().button_padding = Vec2::new(9.0, 0.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), BANNER_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(BANNER_H);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(icons::tinted_fill(
                        icons::LIGHTNING,
                        14.0,
                        palette.warning_text,
                    ));
                    let msg = if let Some(err) = elevation_error {
                        err.to_string()
                    } else {
                        "Maksimum NTFS $MFT hızı için Yönetici olarak yeniden başlat".to_string()
                    };
                    ui.label(
                        RichText::new(msg)
                            .size(12.0)
                            .color(palette.warning_text),
                    );

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.set_height(BANNER_H);
                        if ui
                            .add(
                                egui::Button::new(icons::tinted(
                                    icons::CLOSE,
                                    13.0,
                                    palette.warning_text,
                                ))
                                .frame(false)
                                .min_size(Vec2::new(24.0, BANNER_H)),
                            )
                            .on_hover_text("Bu uyarıyı gizle")
                            .clicked()
                        {
                            actions.dismiss_uac_banner = true;
                        }

                        let btn = egui::Button::new((
                            icons::tinted_fill(icons::SHIELD_CHECK, 13.0, palette.warning_text),
                            RichText::new("Yönetici Olarak Yeniden Başlat")
                                .strong()
                                .size(12.0)
                                .color(palette.warning_text),
                        ))
                        .fill(palette.warning_bg)
                        .stroke(Stroke::new(1.0_f32, palette.warning_border))
                        .corner_radius(CornerRadius::same(CTRL_RADIUS))
                        .min_size(Vec2::new(0.0, BANNER_H - 2.0));
                        if ui.add(btn).clicked() {
                            actions.relaunch_elevated = true;
                        }
                    });
                },
            );
        });
}

/// Slim banner shown when GitHub has a newer release than the running build.
pub fn show_update_banner(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    release: &ReleaseInfo,
    install: &InstallState,
    can_self_update: bool,
    busy: bool,
    actions: &mut ToolbarActions,
) {
    egui::Panel::top("dmap_update_banner")
        .frame(
            egui::Frame::NONE
                .fill(palette.accent_soft)
                .inner_margin(Margin::symmetric(12, 5))
                .stroke(Stroke::new(1.0_f32, palette.accent)),
        )
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = BANNER_H;
            ui.spacing_mut().button_padding = Vec2::new(9.0, 0.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), BANNER_H),
                egui::Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_height(BANNER_H);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(icons::tinted_fill(icons::INFO, 14.0, palette.accent));
                    ui.label(
                        RichText::new(format!(
                            "Yeni sürüm mevcut: v{}  (kullandığınız: v{})",
                            release.version,
                            dmap_core::update::CURRENT_VERSION
                        ))
                        .size(12.0)
                        .color(palette.text_primary),
                    );

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.set_height(BANNER_H);
                        if ui
                            .add(
                                egui::Button::new(icons::tinted(
                                    icons::CLOSE,
                                    13.0,
                                    palette.text_secondary,
                                ))
                                .frame(false)
                                .min_size(Vec2::new(24.0, BANNER_H)),
                            )
                            .on_hover_text("Şimdilik gizle")
                            .clicked()
                        {
                            actions.dismiss_update_banner = true;
                        }

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Bu sürümü atla")
                                        .size(12.0)
                                        .color(palette.text_secondary),
                                )
                                .frame(false)
                                .min_size(Vec2::new(0.0, BANNER_H - 2.0)),
                            )
                            .on_hover_text("Bu sürüm için bir daha bildirim gösterme")
                            .clicked()
                        {
                            actions.skip_update_version = Some(release.version.clone());
                        }

                        let primary = |label: String| {
                            egui::Button::new(
                                RichText::new(label)
                                    .strong()
                                    .size(12.0)
                                    .color(palette.accent),
                            )
                            .fill(palette.bg_elevated)
                            .stroke(Stroke::new(1.0_f32, palette.accent))
                            .corner_radius(CornerRadius::same(CTRL_RADIUS))
                            .min_size(Vec2::new(0.0, BANNER_H - 2.0))
                        };

                        if !can_self_update {
                            if ui
                                .add(primary(format!("{} İndir", icons::ARROW_RIGHT)))
                                .on_hover_text(&release.html_url)
                                .clicked()
                            {
                                actions.open_update_page = Some(release.html_url.clone());
                            }
                            return;
                        }

                        match install {
                            InstallState::Idle => {
                                let size = release
                                    .installer
                                    .as_ref()
                                    .map_or(0, |a| a.size);
                                if ui
                                    .add(primary(format!("{} İndir", icons::ARROW_RIGHT)))
                                    .on_hover_text(format!(
                                        "Kurulum dosyasını indirir ({})",
                                        format_bytes(size)
                                    ))
                                    .clicked()
                                {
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
                                        .desired_width(120.0)
                                        .desired_height(8.0)
                                        .fill(palette.accent),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "İndiriliyor… %{:.0}",
                                        fraction * 100.0
                                    ))
                                    .size(12.0)
                                    .color(palette.text_secondary),
                                );
                            }
                            InstallState::Ready(_) => {
                                let resp = ui.add_enabled(
                                    !busy,
                                    primary(format!(
                                        "{} Güncelle ve yeniden başlat",
                                        icons::REFRESH
                                    )),
                                );
                                let resp = if busy {
                                    resp.on_disabled_hover_text(
                                        "Süren işlem bitince güncelleyebilirsiniz",
                                    )
                                } else {
                                    resp.on_hover_text(
                                        "dmap kapanır, güncelleme kurulur ve uygulama yeniden açılır",
                                    )
                                };
                                if resp.clicked() {
                                    actions.install_update = true;
                                }
                            }
                            InstallState::Failed(err) => {
                                if ui
                                    .add(primary(format!("{} Tekrar dene", icons::REFRESH)))
                                    .clicked()
                                {
                                    actions.start_update_download = true;
                                }
                                if ui
                                    .link(RichText::new("Sürüm sayfası").size(12.0))
                                    .on_hover_text(&release.html_url)
                                    .clicked()
                                {
                                    actions.open_update_page = Some(release.html_url.clone());
                                }
                                ui.label(
                                    RichText::new(format!("{} {err}", icons::WARNING))
                                        .size(12.0)
                                        .color(palette.danger),
                                )
                                .on_hover_text(err);
                            }
                        }
                    });
                },
            );
        });
}

fn format_volume_option(vol: &VolumeInfo) -> String {
    let mount = vol.mount_point.to_string_lossy();
    let label_part = if vol.label.is_empty() {
        String::new()
    } else {
        format!(" ({})", vol.label)
    };
    let mft_tag = match vol.mft_eligibility {
        MftEligibility::Eligible => " · $MFT",
        MftEligibility::RequiresElevation => " · NTFS",
        _ => "",
    };
    format!(
        "{}{}  [{} / {}{}]",
        mount,
        label_part,
        format_bytes(vol.used_bytes()),
        format_bytes(vol.total_bytes),
        mft_tag
    )
}

fn combo_label_for_target(target_path: &str, volumes: &[VolumeInfo]) -> String {
    if target_path.trim().is_empty() {
        return "Sürücü veya klasör seçin...".to_string();
    }
    for vol in volumes {
        let mount = vol.mount_point.to_string_lossy();
        if paths_equal_ignore_case(target_path, &mount) {
            return format_volume_option(vol);
        }
    }
    let chars: Vec<char> = target_path.chars().collect();
    if chars.len() > 30 {
        let tail: String = chars[chars.len() - 27..].iter().collect();
        format!("...{tail}")
    } else {
        target_path.to_string()
    }
}

pub fn paths_equal_ignore_case(a: &str, b: &str) -> bool {
    let a_trim = a.trim().trim_end_matches(['\\', '/']);
    let b_trim = b.trim().trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        a_trim.eq_ignore_ascii_case(b_trim)
    }
    #[cfg(not(windows))]
    {
        a_trim == b_trim
    }
}

/// Resolves the [`VolumeInfo`] corresponding to the user's currently selected target path.
pub fn find_volume_for_target<'a>(
    target_path: &str,
    volumes: &'a [VolumeInfo],
) -> Option<&'a VolumeInfo> {
    if target_path.trim().is_empty() {
        return None;
    }
    let target_norm = target_path.trim().to_ascii_lowercase();
    let mut best: Option<(usize, &VolumeInfo)> = None;
    for vol in volumes {
        let mount = vol.mount_point.to_string_lossy().to_ascii_lowercase();
        if target_norm.starts_with(&mount)
            || (mount.ends_with('\\') && target_norm == mount.trim_end_matches('\\'))
        {
            let score = mount.len();
            if best.is_none_or(|(prev, _)| score > prev) {
                best = Some((score, vol));
            }
        }
    }
    best.map(|(_, v)| v)
}
