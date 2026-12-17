//! Deterministic, high-contrast extension color palette shared between the Cushion Treemap
//! renderer and desktop UI components (Extension Breakdown, Tree View).

use dmap_core::{ExtId, ExtInterner};
use serde::{Deserialize, Serialize};

/// 8-bit sRGB color triplet `[R, G, B]`.
pub type Rgb = [u8; 3];

/// Curated Treemap & Extension color palette presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TreemapPalettePreset {
    /// Balanced high-contrast category palette (default).
    #[default]
    Default,
    /// High-saturation vivid spectrum for maximum visual separation.
    Vibrant,
    /// Soft low-fatigue pastel palette.
    Pastel,
    /// Cool oceanic cyan / indigo / teal / slate tones.
    Ocean,
    /// Colorblind-friendly palette inspired by Okabe-Ito.
    ColorblindSafe,
}

impl TreemapPalettePreset {
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Vibrant,
        Self::Pastel,
        Self::Ocean,
        Self::ColorblindSafe,
    ];

    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Default => "Varsayılan (Dengeli)",
            Self::Vibrant => "Canlı (Yüksek Kontrast)",
            Self::Pastel => "Pastel (Yumuşak)",
            Self::Ocean => "Okyanus (Soğuk Tonlar)",
            Self::ColorblindSafe => "Renk Körlüğü Dostu (Okabe-Ito)",
        }
    }
}

/// Default color for extensionless files.
pub const EXTENSIONLESS_RGB: Rgb = [132, 144, 162];

/// Default color for collapsed directories whose children fell below the sub-pixel threshold.
pub const COLLAPSED_DIR_RGB: Rgb = [118, 134, 156];

/// Color for `[Free Space]` virtual nodes.
pub const FREE_SPACE_RGB: Rgb = [74, 152, 118];

/// Color for `[Unknown / Reserved]` and other synthetic virtual nodes.
pub const VIRTUAL_OTHER_RGB: Rgb = [138, 122, 214];

/// Precomputed `ExtId -> Rgb` lookup table for $O(1)$ color resolution during rasterization.
#[derive(Debug, Clone)]
pub struct ExtColorTable {
    colors: Vec<Rgb>,
    other_color: Rgb,
}

impl ExtColorTable {
    /// Builds a flat lookup table covering every extension currently interned in `interner`
    /// using the default palette preset.
    pub fn from_interner(interner: &ExtInterner) -> Self {
        Self::from_interner_with_preset(interner, TreemapPalettePreset::Default)
    }

    /// Builds a flat lookup table covering every extension currently interned in `interner`
    /// using `preset`.
    pub fn from_interner_with_preset(
        interner: &ExtInterner,
        preset: TreemapPalettePreset,
    ) -> Self {
        let count = interner.len() + 1;
        let mut colors = Vec::with_capacity(count);
        colors.push(EXTENSIONLESS_RGB); // index 0 = ExtId::NONE
        for raw_idx in 1..count {
            let ext_id = ExtId(raw_idx as u16);
            colors.push(extension_rgb_for_preset(interner.resolve(ext_id), preset));
        }
        Self {
            colors,
            other_color: extension_rgb_for_preset(Some("<other>"), preset),
        }
    }

    /// Resolves the RGB color for `ext_id` in $O(1)$ time with zero hashing.
    #[inline]
    pub fn color_of(&self, ext_id: ExtId) -> Rgb {
        if ext_id == ExtId::OTHER {
            self.other_color
        } else {
            self.colors
                .get(ext_id.index())
                .copied()
                .unwrap_or(EXTENSIONLESS_RGB)
        }
    }
}

/// Returns a deterministic, high-contrast RGB color for a lowercase file extension (without `.`)
/// using the default palette.
pub fn extension_rgb(ext: Option<&str>) -> Rgb {
    extension_rgb_for_preset(ext, TreemapPalettePreset::Default)
}

/// Returns a deterministic RGB color for a lowercase file extension under `preset`.
pub fn extension_rgb_for_preset(ext: Option<&str>, preset: TreemapPalettePreset) -> Rgb {
    let Some(ext) = ext else {
        return EXTENSIONLESS_RGB;
    };

    let cat_idx = match ext {
        // 0: Video
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "m2ts" => Some(0),
        // 1: Audio
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "opus" | "wma" => Some(1),
        // 2: Images / Design
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "psd" | "tif" | "tiff"
        | "raw" | "heic" | "ico" => Some(2),
        // 3: Archives / Packages
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" | "bz2" | "cab" | "nupkg" | "whl" => {
            Some(3)
        }
        // 4: Disk Images / Virtual Machines
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd" | "dmg" => {
            Some(4)
        }
        // 5: Executables / Native Binaries
        "exe" | "dll" | "sys" | "msi" | "msix" | "so" | "dylib" | "bin" | "lib" | "a" | "rlib"
        | "pdb" | "obj" | "o" => Some(5),
        // 6: Source Code & Config
        "rs" | "c" | "cpp" | "cc" | "h" | "hpp" | "py" | "js" | "ts" | "tsx" | "jsx" | "go"
        | "java" | "cs" | "swift" | "kt" | "rb" | "php" | "toml" | "yaml" | "yml" | "json"
        | "xml" | "html" | "css" | "sql" | "sh" | "ps1" | "bat" => Some(6),
        // 7: Documents & E-books
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf"
        | "csv" | "epub" => Some(7),
        // 8: Databases, Game Packs & ML Weights
        "db" | "sqlite" | "sqlite3" | "mdb" | "parquet" | "safetensors" | "gguf" | "onnx"
        | "pt" | "ckpt" | "pak" => Some(8),
        // 9: Logs / Temp / Cache
        "log" | "tmp" | "bak" | "dmp" | "etl" | "cache" => Some(9),
        _ => None,
    };

    if let Some(idx) = cat_idx {
        return category_palette(preset)[idx];
    }

    hash_hsl_rgb_for_preset(ext, preset)
}

const fn category_palette(preset: TreemapPalettePreset) -> [Rgb; 10] {
    match preset {
        TreemapPalettePreset::Default => [
            [228, 86, 108],  // Video
            [232, 134, 62],  // Audio
            [76, 188, 128],  // Image
            [228, 178, 54],  // Archive
            [172, 104, 232], // Disk image
            [72, 152, 238],  // Executable
            [56, 192, 198],  // Code
            [108, 138, 224], // Document
            [218, 104, 178], // Database / Weights
            [154, 162, 174], // Logs / Temp
        ],
        TreemapPalettePreset::Vibrant => [
            [248, 56, 92],
            [255, 132, 24],
            [36, 212, 118],
            [250, 200, 20],
            [184, 72, 255],
            [40, 148, 255],
            [20, 216, 224],
            [92, 122, 255],
            [246, 68, 188],
            [148, 164, 186],
        ],
        TreemapPalettePreset::Pastel => [
            [224, 142, 154],
            [232, 172, 128],
            [134, 206, 164],
            [228, 202, 128],
            [188, 152, 228],
            [136, 182, 232],
            [126, 204, 208],
            [156, 172, 226],
            [218, 150, 196],
            [168, 176, 188],
        ],
        TreemapPalettePreset::Ocean => [
            [58, 134, 214],
            [72, 178, 206],
            [48, 188, 158],
            [102, 156, 224],
            [114, 108, 216],
            [44, 112, 186],
            [62, 204, 196],
            [132, 168, 214],
            [86, 142, 196],
            [128, 148, 166],
        ],
        TreemapPalettePreset::ColorblindSafe => [
            [213, 94, 0],    // Vermilion
            [230, 159, 0],   // Orange
            [0, 158, 115],   // Bluish green
            [240, 228, 66],  // Yellow
            [204, 121, 167], // Reddish purple
            [0, 114, 178],   // Blue
            [86, 180, 233],  // Sky blue
            [128, 168, 218], // Soft blue
            [186, 118, 154], // Muted plum
            [154, 160, 168], // Neutral gray
        ],
    }
}

fn hash_hsl_rgb_for_preset(text: &str, preset: TreemapPalettePreset) -> Rgb {
    // 64-bit FNV-1a hash
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in text.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let (hue, sat, light) = match preset {
        TreemapPalettePreset::Default => (
            (hash % 360) as f32,
            0.56 + (((hash >> 12) % 18) as f32) * 0.01,
            0.54 + (((hash >> 20) % 10) as f32) * 0.01,
        ),
        TreemapPalettePreset::Vibrant => (
            (hash % 360) as f32,
            0.78 + (((hash >> 12) % 16) as f32) * 0.01,
            0.52 + (((hash >> 20) % 8) as f32) * 0.01,
        ),
        TreemapPalettePreset::Pastel => (
            (hash % 360) as f32,
            0.42 + (((hash >> 12) % 14) as f32) * 0.01,
            0.68 + (((hash >> 20) % 8) as f32) * 0.01,
        ),
        TreemapPalettePreset::Ocean => (
            165.0 + ((hash % 95) as f32),
            0.48 + (((hash >> 12) % 22) as f32) * 0.01,
            0.48 + (((hash >> 20) % 16) as f32) * 0.01,
        ),
        TreemapPalettePreset::ColorblindSafe => {
            // Avoid red-green confusion band by sampling blue/cyan/amber/magenta anchors.
            const SAFE_HUES: [f32; 6] = [200.0, 218.0, 38.0, 52.0, 326.0, 172.0];
            let h = SAFE_HUES[(hash as usize) % SAFE_HUES.len()]
                + (((hash >> 8) % 14) as f32 - 7.0);
            (
                h.rem_euclid(360.0),
                0.62 + (((hash >> 12) % 16) as f32) * 0.01,
                0.50 + (((hash >> 20) % 14) as f32) * 0.01,
            )
        }
    };
    hsl_to_rgb(hue, sat, light)
}

/// Returns a human-readable category label for well-known extensions.
pub fn extension_category(ext: Option<&str>) -> &'static str {
    let Some(ext) = ext else {
        return "Uzantısız";
    };
    match ext {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "m2ts" => "Video",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "opus" | "wma" => "Ses",
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "psd" | "tif" | "tiff"
        | "raw" | "heic" | "ico" => "Görsel",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" | "bz2" | "cab" | "nupkg" | "whl" => {
            "Arşiv"
        }
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd" | "dmg" => {
            "Disk İmajı"
        }
        "exe" | "dll" | "sys" | "msi" | "msix" | "so" | "dylib" | "bin" | "lib" | "a" | "rlib"
        | "pdb" | "obj" | "o" => "İkili / Derleme",
        "rs" | "c" | "cpp" | "cc" | "h" | "hpp" | "py" | "js" | "ts" | "tsx" | "jsx" | "go"
        | "java" | "cs" | "swift" | "kt" | "rb" | "php" | "toml" | "yaml" | "yml" | "json"
        | "xml" | "html" | "css" | "sql" | "sh" | "ps1" | "bat" => "Kod / Metin",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf"
        | "csv" | "epub" => "Belge",
        "db" | "sqlite" | "sqlite3" | "mdb" | "parquet" | "safetensors" | "gguf" | "onnx"
        | "pt" | "ckpt" | "pak" => "Veri / Paket",
        "log" | "tmp" | "bak" | "dmp" | "etl" | "cache" => "Günlük / Geçici",
        _ => "Dosya",
    }
}

/// Returns a distinct color for synthetic/virtual nodes (e.g. `[Free Space]`, `[Unknown / Reserved]`).
pub fn virtual_node_rgb(name: &str) -> Rgb {
    if name.contains("Free") || name.contains("Boş") {
        FREE_SPACE_RGB
    } else {
        VIRTUAL_OTHER_RGB
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = (h / 60.0) % 6.0;
    let x = c * (1.0 - (h_prime % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h_prime as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    [
        ((r1 + m).clamp(0.0, 1.0) * 255.0) as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0) as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0) as u8,
    ]
}
