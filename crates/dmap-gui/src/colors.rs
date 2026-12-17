//! Theme palette (`System` / `Dark` / `Light`), deterministic extension color assignment
//! synced with [`dmap_treemap::TreemapPalettePreset`], and usage bar colors.

use std::sync::atomic::{AtomicU8, Ordering};

use dmap_treemap::TreemapPalettePreset;
use eframe::egui::{self, Color32, Stroke, Theme, Visuals};
use serde::{Deserialize, Serialize};

static ACTIVE_PALETTE_PRESET: AtomicU8 = AtomicU8::new(0);

fn encode_preset(preset: TreemapPalettePreset) -> u8 {
    match preset {
        TreemapPalettePreset::Default => 0,
        TreemapPalettePreset::Vibrant => 1,
        TreemapPalettePreset::Pastel => 2,
        TreemapPalettePreset::Ocean => 3,
        TreemapPalettePreset::ColorblindSafe => 4,
    }
}

fn decode_preset(raw: u8) -> TreemapPalettePreset {
    match raw {
        1 => TreemapPalettePreset::Vibrant,
        2 => TreemapPalettePreset::Pastel,
        3 => TreemapPalettePreset::Ocean,
        4 => TreemapPalettePreset::ColorblindSafe,
        _ => TreemapPalettePreset::Default,
    }
}

/// Updates the active extension color palette used by UI swatches and treemap tooltips.
#[inline]
pub fn set_active_palette_preset(preset: TreemapPalettePreset) {
    ACTIVE_PALETTE_PRESET.store(encode_preset(preset), Ordering::Relaxed);
}

/// Returns the currently active extension color palette preset.
#[inline]
pub fn active_palette_preset() -> TreemapPalettePreset {
    decode_preset(ACTIVE_PALETTE_PRESET.load(Ordering::Relaxed))
}

/// Theme preference for the desktop application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    /// Follow the host OS light/dark appearance automatically.
    System,
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Dark, Self::Light];

    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::System => "Sistem",
            Self::Dark => "Koyu",
            Self::Light => "Açık",
        }
    }

    /// Resolves `self` to a concrete dark (`true`) or light (`false`) boolean using `ctx`.
    pub fn resolve_is_dark(self, ctx: &egui::Context) -> bool {
        match self {
            Self::Dark => true,
            Self::Light => false,
            Self::System => match ctx.system_theme() {
                Some(Theme::Light) => false,
                Some(Theme::Dark) => true,
                None => detect_os_prefers_dark(),
            },
        }
    }

    /// Cycles `System -> Dark -> Light -> System`.
    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::System,
        }
    }
}

#[cfg(windows)]
fn detect_os_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut data: u32 = 0;
    let mut data_size: u32 = std::mem::size_of::<u32>() as u32;
    let mut value_type: u32 = REG_DWORD;

    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            &mut value_type,
            (&mut data as *mut u32).cast(),
            &mut data_size,
        )
    };
    if status == 0 {
        data == 0 // 0 = Dark mode, 1 = Light mode
    } else {
        true
    }
}

#[cfg(not(windows))]
fn detect_os_prefers_dark() -> bool {
    true
}

/// Semantic UI color tokens derived from the resolved light/dark theme.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_canvas: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub row_alt: Color32,
    pub row_hover: Color32,
    pub row_selected: Color32,
    pub border_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub folder_icon: Color32,
    pub file_icon: Color32,
    pub virtual_icon: Color32,
    pub warning_bg: Color32,
    pub warning_border: Color32,
    pub warning_text: Color32,
    pub success: Color32,
    pub danger: Color32,
    pub bar_track: Color32,
}

impl ThemePalette {
    pub fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                bg_canvas: Color32::from_rgb(18, 20, 24),
                bg_surface: Color32::from_rgb(24, 27, 33),
                bg_elevated: Color32::from_rgb(31, 35, 43),
                row_alt: Color32::from_rgb(27, 30, 37),
                row_hover: Color32::from_rgb(37, 42, 52),
                row_selected: Color32::from_rgb(38, 66, 102),
                border_subtle: Color32::from_rgb(46, 52, 64),
                text_primary: Color32::from_rgb(232, 236, 243),
                text_secondary: Color32::from_rgb(166, 176, 192),
                text_muted: Color32::from_rgb(112, 122, 140),
                accent: Color32::from_rgb(76, 166, 255),
                accent_soft: Color32::from_rgb(34, 58, 86),
                folder_icon: Color32::from_rgb(240, 188, 72),
                file_icon: Color32::from_rgb(142, 158, 182),
                virtual_icon: Color32::from_rgb(138, 126, 226),
                warning_bg: Color32::from_rgb(50, 39, 20),
                warning_border: Color32::from_rgb(176, 124, 38),
                warning_text: Color32::from_rgb(248, 212, 132),
                success: Color32::from_rgb(72, 199, 126),
                danger: Color32::from_rgb(235, 96, 96),
                bar_track: Color32::from_rgb(36, 40, 49),
            }
        } else {
            Self {
                bg_canvas: Color32::from_rgb(243, 245, 248),
                bg_surface: Color32::from_rgb(252, 253, 255),
                bg_elevated: Color32::from_rgb(236, 240, 246),
                row_alt: Color32::from_rgb(247, 249, 252),
                row_hover: Color32::from_rgb(232, 240, 250),
                row_selected: Color32::from_rgb(206, 228, 252),
                border_subtle: Color32::from_rgb(212, 219, 230),
                text_primary: Color32::from_rgb(26, 31, 40),
                text_secondary: Color32::from_rgb(78, 88, 104),
                text_muted: Color32::from_rgb(126, 136, 152),
                accent: Color32::from_rgb(24, 114, 214),
                accent_soft: Color32::from_rgb(218, 234, 252),
                folder_icon: Color32::from_rgb(214, 150, 28),
                file_icon: Color32::from_rgb(102, 114, 134),
                virtual_icon: Color32::from_rgb(112, 92, 204),
                warning_bg: Color32::from_rgb(255, 246, 224),
                warning_border: Color32::from_rgb(214, 158, 46),
                warning_text: Color32::from_rgb(128, 84, 10),
                success: Color32::from_rgb(30, 148, 86),
                danger: Color32::from_rgb(208, 52, 52),
                bar_track: Color32::from_rgb(226, 231, 239),
            }
        }
    }

    /// Configures `egui::Visuals` to match this palette cleanly with crisp, high-contrast
    /// button and menu typography.
    pub fn apply_visuals(self, is_dark: bool) -> Visuals {
        let mut visuals = if is_dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        let hover_fg = if is_dark {
            Color32::WHITE
        } else {
            self.text_primary
        };
        visuals.override_text_color = Some(self.text_primary);
        visuals.panel_fill = self.bg_surface;
        visuals.window_fill = self.bg_surface;
        visuals.extreme_bg_color = self.bg_canvas;
        visuals.faint_bg_color = self.row_alt;
        visuals.selection.bg_fill = self.row_selected;
        visuals.selection.stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border_subtle);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text_secondary);
        visuals.widgets.inactive.bg_fill = self.bg_elevated;
        visuals.widgets.inactive.weak_bg_fill = self.bg_elevated;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.border_subtle);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text_primary);
        visuals.widgets.hovered.bg_fill = self.row_hover;
        visuals.widgets.hovered.weak_bg_fill = self.row_hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, hover_fg);
        visuals.widgets.active.bg_fill = self.accent_soft;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, hover_fg);
        visuals.widgets.open.bg_fill = self.row_hover;
        visuals.widgets.open.weak_bg_fill = self.row_hover;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, self.accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, hover_fg);
        visuals.handle_shape = egui::style::HandleShape::Circle;
        visuals.slider_trailing_fill = true;
        visuals
    }
}

/// Returns a deterministic, high-contrast color for a file extension (lowercase, without leading `.`)
/// synced with the active [`TreemapPalettePreset`].
pub fn extension_color(ext: Option<&str>) -> Color32 {
    let [r, g, b] = dmap_treemap::extension_rgb_for_preset(ext, active_palette_preset());
    Color32::from_rgb(r, g, b)
}

/// Returns a short category label for well-known extensions.
pub fn extension_category(ext: Option<&str>) -> &'static str {
    dmap_treemap::extension_category(ext)
}

/// Returns a crisp usage bar fill color based on tree depth (matching WinDirStat/WizTree readability).
pub fn depth_bar_color(depth: u16, ratio: f32) -> Color32 {
    const DEPTH_COLORS: [Color32; 6] = [
        Color32::from_rgb(76, 166, 255),  // depth 0 (root) - sky blue
        Color32::from_rgb(64, 194, 146),  // depth 1 - emerald
        Color32::from_rgb(236, 174, 62),  // depth 2 - amber
        Color32::from_rgb(224, 108, 128), // depth 3 - coral
        Color32::from_rgb(162, 124, 232), // depth 4 - violet
        Color32::from_rgb(92, 186, 206),  // depth 5+ - teal
    ];
    let base = DEPTH_COLORS[(depth as usize) % DEPTH_COLORS.len()];
    if ratio >= 0.75 {
        base
    } else {
        Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 215)
    }
}
