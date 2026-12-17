//! Offscreen RGBA8 Cushion Treemap rasterizer and $O(1)$ pixel-to-`NodeId` hit buffer.

use std::time::Instant;

use dmap_core::{ExtId, NodeId, SizeMetric, TreeArena};
use rustc_hash::FxHashMap;

use crate::cushion::CushionParams;
use crate::layout::{LayoutOptions, TreemapRect, compute_layout};
use crate::palette::{
    COLLAPSED_DIR_RGB, ExtColorTable, Rgb, TreemapPalettePreset, virtual_node_rgb,
};

/// Input parameters controlling an offscreen Treemap render pass.
#[derive(Debug, Clone, Copy)]
pub struct TreemapRenderOptions {
    pub width: u32,
    pub height: u32,
    pub root: NodeId,
    pub size_metric: SizeMetric,
    /// Set to `true` when `arena.children(dir)` is already sorted descending by `size_metric`.
    pub children_presorted: bool,
    pub cushion: CushionParams,
    /// Color palette preset used for extension coloring.
    pub palette: TreemapPalettePreset,
    /// When `Some(ext)`, files matching `ext` remain vivid while all other tiles are dimmed.
    pub highlight_ext: Option<ExtId>,
    /// Canvas background color `[R, G, B]`.
    pub background_rgb: Rgb,
}

/// Telemetry collected during a single Treemap render pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct TreemapRenderStats {
    pub leaf_count: usize,
    pub nodes_visited: usize,
    pub collapsed_subtrees: usize,
    pub layout_ms: f32,
    pub raster_ms: f32,
}

impl TreemapRenderStats {
    #[inline]
    pub fn total_ms(&self) -> f32 {
        self.layout_ms + self.raster_ms
    }
}

/// Cached offscreen Treemap image together with its $O(1)$ hit-testing buffer and node bounds map.
#[derive(Debug, Clone)]
pub struct TreemapImage {
    pub width: u32,
    pub height: u32,
    pub root: NodeId,
    /// Unmultiplied RGBA8 pixel buffer (`width * height * 4` bytes, row-major top-to-bottom).
    pub rgba: Vec<u8>,
    /// Parallel `width * height` pixel-to-[`NodeId`] buffer for $O(1)$ pointer hit-testing.
    pub hit_buffer: Vec<NodeId>,
    /// Exact screen-space bounding rectangles for all visited directories and visible leaves.
    pub node_rects: FxHashMap<NodeId, TreemapRect>,
    pub stats: TreemapRenderStats,
}

impl TreemapImage {
    /// Returns the [`NodeId`] under pixel `(px, py)` in $O(1)$ time.
    #[inline]
    pub fn hit_test(&self, px: u32, py: u32) -> Option<NodeId> {
        if px >= self.width || py >= self.height {
            return None;
        }
        let idx = (py as usize)
            .saturating_mul(self.width as usize)
            .saturating_add(px as usize);
        let id = *self.hit_buffer.get(idx)?;
        id.is_some().then_some(id)
    }

    /// Returns the exact screen-space rectangle of `node`, if laid out in this image.
    #[inline]
    pub fn rect_for_node(&self, node: NodeId) -> Option<TreemapRect> {
        self.node_rects.get(&node).copied()
    }

    /// Resolves the screen-space rectangle for `node`, walking up `parent` links if `node` was
    /// collapsed inside a sub-pixel directory.
    ///
    /// Returns `Some((rect, true))` for an exact match, or `Some((ancestor_rect, false))` when
    /// falling back to the nearest enclosing laid-out ancestor.
    pub fn visible_rect_for_node(
        &self,
        node: NodeId,
        arena: &TreeArena,
    ) -> Option<(TreemapRect, bool)> {
        if node.is_none() || node.index() >= arena.len() {
            return None;
        }
        if let Some(&rect) = self.node_rects.get(&node) {
            return Some((rect, true));
        }

        let mut cur = arena[node].parent;
        let mut guard = 0usize;
        while cur.is_some() && cur.index() < arena.len() && guard < 256 {
            if let Some(&rect) = self.node_rects.get(&cur) {
                return Some((rect, false));
            }
            let next = arena[cur].parent;
            if next == cur {
                break;
            }
            cur = next;
            guard += 1;
        }
        None
    }
}

/// Computes the Squarified Cushion Treemap layout and rasterizes it into an offscreen RGBA8
/// [`TreemapImage`] with a parallel $O(1)$ `NodeId` hit buffer.
///
/// Periodically invokes `is_cancelled()`; returns `None` promptly if cancelled mid-render.
pub fn render_treemap<F>(
    arena: &TreeArena,
    opts: TreemapRenderOptions,
    is_cancelled: F,
) -> Option<TreemapImage>
where
    F: Fn() -> bool,
{
    let t_layout = Instant::now();
    let layout = compute_layout(
        arena,
        LayoutOptions {
            width: opts.width,
            height: opts.height,
            root: opts.root,
            size_metric: opts.size_metric,
            children_presorted: opts.children_presorted,
            cushion: opts.cushion,
        },
        &is_cancelled,
    )?;
    let layout_ms = t_layout.elapsed().as_secs_f32() * 1000.0;

    let t_raster = Instant::now();
    let width = opts.width as usize;
    let height = opts.height as usize;
    let pixel_count = width.saturating_mul(height);

    let mut rgba = vec![0u8; pixel_count.saturating_mul(4)];
    let bg = [
        opts.background_rgb[0],
        opts.background_rgb[1],
        opts.background_rgb[2],
        255,
    ];
    for chunk in rgba.as_chunks_mut::<4>().0 {
        *chunk = bg;
    }

    let mut hit_buffer = vec![NodeId::NONE; pixel_count];

    if pixel_count == 0 || layout.leaves.is_empty() {
        return Some(TreemapImage {
            width: opts.width,
            height: opts.height,
            root: opts.root,
            rgba,
            hit_buffer,
            node_rects: layout.node_rects,
            stats: TreemapRenderStats {
                leaf_count: 0,
                nodes_visited: layout.nodes_visited,
                collapsed_subtrees: layout.collapsed_subtrees,
                layout_ms,
                raster_ms: t_raster.elapsed().as_secs_f32() * 1000.0,
            },
        });
    }

    let color_table = ExtColorTable::from_interner_with_preset(arena.extensions(), opts.palette);
    let light = opts.cushion.normalized_light();
    let ambient = opts.cushion.ambient.clamp(0.0, 0.95);
    let diffuse = (1.0 - ambient).max(0.05);
    let brightness = opts.cushion.brightness.clamp(0.2, 1.5);
    let grid_lines = opts.cushion.grid_lines;
    let dir_frame_rgb = blend_rgb(opts.background_rgb, [110, 122, 140], 0.35);

    for (leaf_idx, leaf) in layout.leaves.iter().enumerate() {
        if (leaf_idx & 0x1FF) == 0 && is_cancelled() {
            return None;
        }

        let x0 = (leaf.rect.x.round() as i32).clamp(0, width as i32) as usize;
        let x1 = (leaf.rect.right().round() as i32).clamp(0, width as i32) as usize;
        let y0 = (leaf.rect.y.round() as i32).clamp(0, height as i32) as usize;
        let y1 = (leaf.rect.bottom().round() as i32).clamp(0, height as i32) as usize;

        if x1 <= x0 || y1 <= y0 {
            continue;
        }

        let (base_rgb, tile_brightness) = resolve_leaf_color(
            arena,
            &color_table,
            leaf,
            dir_frame_rgb,
            opts.highlight_ext,
            brightness,
        );

        let draw_grid = grid_lines && !leaf.is_dir_frame && (x1 - x0) >= 3 && (y1 - y0) >= 3;
        let surf = leaf.surface;

        // Precompute y-independent x normals? Even faster: hoist ny per scanline!
        for py in y0..y1 {
            let py_f = py as f64 + 0.5;
            let ny = 2.0 * surf.s_y2 * py_f - surf.s_y1;
            let ny_term = ny * light[1] + light[2];
            let ny2_plus_1 = ny * ny + 1.0;

            let row_offset = py * width;
            let is_top_border = draw_grid && py == y0;

            for px in x0..x1 {
                let idx = row_offset + px;
                hit_buffer[idx] = leaf.rect.node;

                let px_f = px as f64 + 0.5;
                let nx = 2.0 * surf.s_x2 * px_f - surf.s_x1;
                let cos_angle = (nx * light[0] + ny_term) / (nx * nx + ny2_plus_1).sqrt();
                let mut intensity =
                    (ambient + diffuse * cos_angle.max(0.0)).clamp(0.0, 1.35) * tile_brightness;

                if is_top_border || (draw_grid && px == x0) {
                    intensity *= 0.62;
                }

                let dst = idx * 4;
                if intensity <= 1.0 {
                    rgba[dst] = (f64::from(base_rgb[0]) * intensity).clamp(0.0, 255.0) as u8;
                    rgba[dst + 1] = (f64::from(base_rgb[1]) * intensity).clamp(0.0, 255.0) as u8;
                    rgba[dst + 2] = (f64::from(base_rgb[2]) * intensity).clamp(0.0, 255.0) as u8;
                } else {
                    let spec = ((intensity - 1.0) * 110.0).min(75.0);
                    rgba[dst] = (f64::from(base_rgb[0]) + spec).clamp(0.0, 255.0) as u8;
                    rgba[dst + 1] = (f64::from(base_rgb[1]) + spec).clamp(0.0, 255.0) as u8;
                    rgba[dst + 2] = (f64::from(base_rgb[2]) + spec).clamp(0.0, 255.0) as u8;
                }
                rgba[dst + 3] = 255;
            }
        }
    }

    let raster_ms = t_raster.elapsed().as_secs_f32() * 1000.0;
    Some(TreemapImage {
        width: opts.width,
        height: opts.height,
        root: opts.root,
        rgba,
        hit_buffer,
        node_rects: layout.node_rects,
        stats: TreemapRenderStats {
            leaf_count: layout.leaves.len(),
            nodes_visited: layout.nodes_visited,
            collapsed_subtrees: layout.collapsed_subtrees,
            layout_ms,
            raster_ms,
        },
    })
}

#[inline]
fn resolve_leaf_color(
    arena: &TreeArena,
    color_table: &ExtColorTable,
    leaf: &crate::layout::CushionLeaf,
    dir_frame_rgb: Rgb,
    highlight_ext: Option<ExtId>,
    brightness: f64,
) -> (Rgb, f64) {
    if leaf.is_dir_frame {
        let factor = if highlight_ext.is_some() { 0.45 } else { 0.80 };
        return (dir_frame_rgb, brightness * factor);
    }

    let raw_rgb = if leaf.is_virtual {
        virtual_node_rgb(arena.name(leaf.rect.node))
    } else if leaf.is_collapsed_dir {
        if leaf.ext_id.is_none() {
            COLLAPSED_DIR_RGB
        } else {
            // Softly blend dominant child extension color with slate so collapsed clusters remain readable.
            blend_rgb(COLLAPSED_DIR_RGB, color_table.color_of(leaf.ext_id), 0.55)
        }
    } else {
        color_table.color_of(leaf.ext_id)
    };

    let Some(target_ext) = highlight_ext else {
        return (raw_rgb, brightness);
    };

    if !leaf.is_virtual && !leaf.is_collapsed_dir && leaf.ext_id == target_ext {
        // Highlighted matching file: vivid and slightly lifted.
        (raw_rgb, (brightness * 1.12).min(1.45))
    } else if leaf.is_collapsed_dir && !leaf.ext_id.is_none() && leaf.ext_id == target_ext {
        // Collapsed folder whose dominant file extension matches.
        (raw_rgb, brightness * 0.85)
    } else {
        // Non-matching tile: desaturate and dim sharply so matching extensions stand out immediately.
        (desaturate_rgb(raw_rgb, 0.78), brightness * 0.28)
    }
}

#[inline]
fn blend_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let inv = 1.0 - t;
    [
        (f32::from(a[0]) * inv + f32::from(b[0]) * t).clamp(0.0, 255.0) as u8,
        (f32::from(a[1]) * inv + f32::from(b[1]) * t).clamp(0.0, 255.0) as u8,
        (f32::from(a[2]) * inv + f32::from(b[2]) * t).clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn desaturate_rgb(rgb: Rgb, amount: f32) -> Rgb {
    let luma = 0.299 * f32::from(rgb[0]) + 0.587 * f32::from(rgb[1]) + 0.114 * f32::from(rgb[2]);
    let inv = 1.0 - amount;
    [
        (f32::from(rgb[0]) * inv + luma * amount).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * inv + luma * amount).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * inv + luma * amount).clamp(0.0, 255.0) as u8,
    ]
}
