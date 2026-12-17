//! Cushion shading math based on van Wijk & van de Wetering (1999),
//! *"Cushion Treemaps: Visualization of Hierarchical Information"*.
//!
//! Each node in the hierarchy adds an axis-aligned parabolic ridge to its parent's
//! accumulated quadratic height field:
//!
//! $$z(x, y) = -s_{x2} x^2 + s_{x1} x - s_{y2} y^2 + s_{y1} y + c$$
//!
//! Because the ridge amplitude scales proportionally with the rectangle span $(x_2 - x_1)$,
//! edge slopes remain scale-invariant across deeply nested folders of wildly different pixel
//! sizes.

use serde::{Deserialize, Serialize};

use crate::palette::Rgb;

/// Configurable visual parameters for Cushion Treemap layout and lighting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CushionParams {
    /// Initial parabolic ridge height `h` at depth 0 (`0.0` produces a flat treemap).
    pub height: f64,
    /// Per-level multiplicative decay factor `f` (`h_depth = height * scale_factor^depth`).
    pub scale_factor: f64,
    /// Ambient light contribution `I_a` in `[0.0, 1.0]`.
    pub ambient: f64,
    /// Overall brightness / diffuse intensity multiplier.
    pub brightness: f64,
    /// Light source direction vector `(x, y, z)` in screen space (`-x` = left, `-y` = top, `+z` = viewer).
    /// Automatically normalized during shading.
    pub light_dir: [f64; 3],
    /// Optional inner padding (in pixels) around directory bounds to visually frame folder nesting.
    pub padding: f32,
    /// Sub-pixel cutoff threshold (in pixels): nodes smaller than this are collapsed into their parent.
    pub min_node_px: f32,
    /// Draws subtle 1 px dark separator lines along tile borders.
    pub grid_lines: bool,
}

impl Default for CushionParams {
    fn default() -> Self {
        Self {
            height: 0.50,
            scale_factor: 0.85,
            ambient: 0.16,
            brightness: 0.92,
            // Classic WinDirStat top-left directional illumination
            light_dir: [-0.95, -0.95, 1.35],
            padding: 0.0,
            min_node_px: 1.5,
            grid_lines: false,
        }
    }
}

impl CushionParams {
    /// Returns the unit-normalized light vector `(lx, ly, lz)` with safe fallback if zeroed.
    #[inline]
    pub fn normalized_light(&self) -> [f64; 3] {
        let [lx, ly, lz] = self.light_dir;
        let len = (lx * lx + ly * ly + lz * lz).sqrt();
        if len <= 1e-9 || !len.is_finite() {
            [-0.50, -0.50, std::f64::consts::FRAC_1_SQRT_2]
        } else {
            [lx / len, ly / len, lz / len]
        }
    }

    /// Quantized equality key useful for detecting parameter changes in UI caches.
    pub fn cache_key(&self) -> [u32; 9] {
        [
            (self.height as f32).to_bits(),
            (self.scale_factor as f32).to_bits(),
            (self.ambient as f32).to_bits(),
            (self.brightness as f32).to_bits(),
            (self.light_dir[0] as f32).to_bits(),
            (self.light_dir[1] as f32).to_bits(),
            (self.light_dir[2] as f32).to_bits(),
            self.padding.to_bits(),
            (self.min_node_px.to_bits() & !1) | u32::from(self.grid_lines),
        ]
    }
}

/// Accumulated quadratic surface coefficients for a Cushion Treemap tile.
///
/// Represents $z(x, y) = -s_{x2} x^2 + s_{x1} x - s_{y2} y^2 + s_{y1} y$.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CushionSurface {
    pub s_x1: f64,
    pub s_x2: f64,
    pub s_y1: f64,
    pub s_y2: f64,
}

impl CushionSurface {
    /// Flat (zero-curvature) initial surface.
    pub const FLAT: Self = Self {
        s_x1: 0.0,
        s_x2: 0.0,
        s_y1: 0.0,
        s_y2: 0.0,
    };

    /// Adds a parabolic cushion ridge spanning `[x1, x2] x [y1, y2]` with height `h`.
    #[inline]
    pub fn add_ridge(&mut self, x1: f64, x2: f64, y1: f64, y2: f64, h: f64) {
        if h <= 1e-9 {
            return;
        }
        let w = x2 - x1;
        if w > 1e-4 {
            let k = 4.0 * h / w;
            self.s_x2 += k;
            self.s_x1 += k * (x1 + x2);
        }
        let ht = y2 - y1;
        if ht > 1e-4 {
            let k = 4.0 * h / ht;
            self.s_y2 += k;
            self.s_y1 += k * (y1 + y2);
        }
    }

    /// Returns a child surface with an additional ridge at `[x1, x2] x [y1, y2]`.
    #[inline]
    pub fn with_ridge(mut self, x1: f64, x2: f64, y1: f64, y2: f64, h: f64) -> Self {
        self.add_ridge(x1, x2, y1, y2, h);
        self
    }

    /// Evaluates the scalar illumination intensity at pixel center `(px, py)` given a normalized
    /// light vector `[lx, ly, lz]`, `ambient` (`I_a`), and `diffuse` (`I_s`).
    #[inline]
    pub fn shade_intensity(&self, px: f64, py: f64, light: [f64; 3], ambient: f64, diffuse: f64) -> f64 {
        // Surface normal pointing toward +z viewer: n = (-dz/dx, -dz/dy, 1)
        // Since dz/dx = s_x1 - 2*s_x2*x, -dz/dx = 2*s_x2*x - s_x1.
        let nx = 2.0 * self.s_x2 * px - self.s_x1;
        let ny = 2.0 * self.s_y2 * py - self.s_y1;
        let cos_angle = (nx * light[0] + ny * light[1] + light[2]) / (nx * nx + ny * ny + 1.0).sqrt();
        let lambert = cos_angle.max(0.0);
        (ambient + diffuse * lambert).clamp(0.0, 1.35)
    }

    /// Applies cushion shading to an sRGB base color and returns `[R, G, B, 255]`.
    #[inline]
    pub fn shade_rgba(&self, base: Rgb, px: f64, py: f64, params: &CushionParams) -> [u8; 4] {
        let light = params.normalized_light();
        let ambient = params.ambient.clamp(0.0, 0.95);
        let diffuse = (1.0 - ambient).max(0.05);
        let brightness = params.brightness.clamp(0.2, 1.5);
        let intensity = self.shade_intensity(px, py, light, ambient, diffuse) * brightness;
        // Subtle highlight lift when intensity exceeds 1.0 (gives crisp 3D sheen without clipping flat).
        let (r, g, b) = if intensity <= 1.0 {
            (
                (f64::from(base[0]) * intensity).clamp(0.0, 255.0) as u8,
                (f64::from(base[1]) * intensity).clamp(0.0, 255.0) as u8,
                (f64::from(base[2]) * intensity).clamp(0.0, 255.0) as u8,
            )
        } else {
            let spec = ((intensity - 1.0) * 110.0).min(75.0);
            (
                (f64::from(base[0]) + spec).clamp(0.0, 255.0) as u8,
                (f64::from(base[1]) + spec).clamp(0.0, 255.0) as u8,
                (f64::from(base[2]) + spec).clamp(0.0, 255.0) as u8,
            )
        };
        [r, g, b, 255]
    }
}
