//! Procedurally rasterized Cushion Treemap application icon for the desktop window & taskbar.
//!
//! Renders a crisp 64×64 RGBA emblem matching `assets/dmap.ico` in <1 ms with zero external
//! image-decoding dependencies.

use std::sync::{Arc, OnceLock};

use eframe::egui::IconData;

static SHARED_WINDOW_ICON: OnceLock<Arc<IconData>> = OnceLock::new();

/// Returns a cached `Arc<IconData>` for main and secondary OS viewports.
pub fn shared_window_icon() -> Arc<IconData> {
    Arc::clone(SHARED_WINDOW_ICON.get_or_init(|| Arc::new(app_window_icon())))
}

/// Generates the 64×64 RGBA window icon for [`eframe::egui::ViewportBuilder::with_icon`].
pub fn app_window_icon() -> IconData {
    const SIZE: u32 = 64;
    let rgba = render_dmap_icon_rgba(SIZE);
    IconData {
        rgba,
        width: SIZE,
        height: SIZE,
    }
}

/// Renders a square `size x size` RGBA8 Cushion Treemap icon.
pub fn render_dmap_icon_rgba(size: u32) -> Vec<u8> {
    let s = size as usize;
    let mut rgba = vec![0u8; s * s * 4];
    let fsize = size as f32;
    let corner_r = fsize * 0.20;
    let pad = fsize * 0.11;
    let gap = (fsize * 0.035).max(1.0);

    // Inner bounding box for the 5-tile squarified treemap emblem
    let x0 = pad;
    let y0 = pad;
    let iw = fsize - 2.0 * pad;
    let ih = fsize - 2.0 * pad;

    // 5 curated Cushion tiles: (x, y, w, h, [r, g, b])
    let split_x = x0 + iw * 0.56;
    let right_x = split_x + gap;
    let right_w = (x0 + iw) - right_x;
    let left_w = split_x - x0;

    let left_split_y = y0 + ih * 0.58;
    let right_split_y1 = y0 + ih * 0.44;
    let right_split_y2 = y0 + ih * 0.74;

    let tiles: [(f32, f32, f32, f32, [f32; 3]); 5] = [
        // Top-left large: cerulean blue
        (x0, y0, left_w, left_split_y - y0, [72.0, 152.0, 238.0]),
        // Bottom-left: emerald green
        (
            x0,
            left_split_y + gap,
            left_w,
            (y0 + ih) - (left_split_y + gap),
            [68.0, 194.0, 134.0],
        ),
        // Top-right: coral crimson
        (right_x, y0, right_w, right_split_y1 - y0, [232.0, 88.0, 112.0]),
        // Mid-right: amber gold
        (
            right_x,
            right_split_y1 + gap,
            right_w,
            right_split_y2 - (right_split_y1 + gap),
            [236.0, 178.0, 56.0],
        ),
        // Bottom-right: vivid violet
        (
            right_x,
            right_split_y2 + gap,
            right_w,
            (y0 + ih) - (right_split_y2 + gap),
            [172.0, 108.0, 236.0],
        ),
    ];

    let light = [-0.54_f32, -0.54_f32, 0.64_f32];

    for py in 0..s {
        let y = py as f32 + 0.5;
        for px in 0..s {
            let x = px as f32 + 0.5;
            let idx = (py * s + px) * 4;

            // Signed distance to rounded outer squircle
            let sd = rounded_box_sdf(
                x - fsize * 0.5,
                y - fsize * 0.5,
                fsize * 0.5 - 1.0,
                fsize * 0.5 - 1.0,
                corner_r,
            );
            let alpha = (0.5 - sd).clamp(0.0, 1.0);
            if alpha <= 0.001 {
                continue;
            }

            // Deep slate background + subtle top rim
            let mut rgb = if sd > -2.0 {
                [56.0_f32, 68.0, 88.0]
            } else {
                [20.0_f32, 24.0, 32.0]
            };

            // Check if inside one of the 5 cushion-shaded tiles
            for &(tx, ty, tw, th, base) in &tiles {
                if x >= tx && x <= tx + tw && y >= ty && y <= ty + th {
                    // Normalized [-1, 1] tile coordinates for parabolic cushion surface
                    let u = ((x - tx) / tw.max(1.0)) * 2.0 - 1.0;
                    let v = ((y - ty) / th.max(1.0)) * 2.0 - 1.0;
                    let nx = u * 1.15;
                    let ny = v * 1.15;
                    let nz = 1.0_f32;
                    let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();
                    let dot = (nx * light[0] + ny * light[1] + nz * light[2]) * inv_len;
                    let shade = (0.28 + 0.92 * dot.max(0.0)).clamp(0.25, 1.22);
                    rgb = if shade <= 1.0 {
                        [base[0] * shade, base[1] * shade, base[2] * shade]
                    } else {
                        let lift = (shade - 1.0) * 90.0;
                        [
                            (base[0] + lift).min(255.0),
                            (base[1] + lift).min(255.0),
                            (base[2] + lift).min(255.0),
                        ]
                    };
                    break;
                }
            }

            rgba[idx] = rgb[0].clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = rgb[1].clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = rgb[2].clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (alpha * 255.0).round() as u8;
        }
    }

    rgba
}

fn rounded_box_sdf(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}
