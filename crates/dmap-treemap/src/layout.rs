//! Squarified Treemap layout algorithm (Bruls, Huizing & van Wijk, 2000) directly over
//! [`dmap_core::TreeArena`].
//!
//! Design highlights:
//! - **Zero extra sorting on the default path**: when `children_presorted == true`, children are
//!   read directly from `arena.children(dir)` in descending size order with zero allocation.
//! - **Sub-pixel cutoff**: directories or tail runs of tiny files smaller than `min_node_px`
//!   collapse into a single aggregate leaf for the parent directory, keeping layout time in the
//!   low milliseconds even on multi-million-file volumes while conserving 100% of canvas area.
//! - **Optional directory padding**: insets directory interior rectangles by `padding` px while
//!   recording exact directory bounding boxes for instant tree-to-treemap selection highlights.

use dmap_core::{ExtId, NodeFlags, NodeId, SizeMetric, TreeArena};
use rustc_hash::FxHashMap;

use crate::cushion::{CushionParams, CushionSurface};

/// Screen-space rectangle bound to a [`NodeId`] in the treemap layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreemapRect {
    pub node: NodeId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl TreemapRect {
    #[inline]
    pub const fn right(&self) -> f32 {
        self.x + self.width
    }

    #[inline]
    pub const fn bottom(&self) -> f32 {
        self.y + self.height
    }

    #[inline]
    pub const fn area(&self) -> f32 {
        self.width * self.height
    }
}

/// A single rasterizable leaf tile emitted by [`compute_layout`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CushionLeaf {
    pub rect: TreemapRect,
    pub surface: CushionSurface,
    pub ext_id: ExtId,
    /// `true` when this tile represents a directory (or remaining tail of tiny children) collapsed
    /// by the sub-pixel cutoff.
    pub is_collapsed_dir: bool,
    /// `true` when this tile represents a synthetic/virtual node (e.g. `[Free Space]`).
    pub is_virtual: bool,
    /// `true` when this tile represents a directory border frame (only emitted when `padding > 0`).
    pub is_dir_frame: bool,
}

/// Configuration for [`compute_layout`].
#[derive(Debug, Clone, Copy)]
pub struct LayoutOptions {
    pub width: u32,
    pub height: u32,
    pub root: NodeId,
    pub size_metric: SizeMetric,
    /// Set to `true` when `arena.children(dir)` is already sorted descending by `size_metric`
    /// (the default after scanning and metric switches) to skip any per-directory sorting.
    pub children_presorted: bool,
    pub cushion: CushionParams,
}

/// Complete Squarified Treemap layout result.
#[derive(Debug, Clone)]
pub struct TreemapLayout {
    pub width: u32,
    pub height: u32,
    pub root: NodeId,
    /// Ordered list of tiles to rasterize (directory frames first when padding > 0, then leaves).
    pub leaves: Vec<CushionLeaf>,
    /// Exact screen-space bounding boxes for every visited directory and visible leaf.
    pub node_rects: FxHashMap<NodeId, TreemapRect>,
    /// Number of tree nodes inspected during layout.
    pub nodes_visited: usize,
    /// Number of subtrees / child tails collapsed by the sub-pixel cutoff.
    pub collapsed_subtrees: usize,
}

/// Computes a Squarified Cushion Treemap layout rooted at `opts.root`.
///
/// Returns `None` if `is_cancelled()` returns `true` mid-computation.
pub fn compute_layout<F>(
    arena: &TreeArena,
    opts: LayoutOptions,
    is_cancelled: F,
) -> Option<TreemapLayout>
where
    F: Fn() -> bool,
{
    let mut layout = TreemapLayout {
        width: opts.width,
        height: opts.height,
        root: opts.root,
        leaves: Vec::new(),
        node_rects: FxHashMap::default(),
        nodes_visited: 0,
        collapsed_subtrees: 0,
    };

    if opts.width == 0
        || opts.height == 0
        || opts.root.is_none()
        || opts.root.index() >= arena.len()
    {
        return Some(layout);
    }

    let root_node = &arena[opts.root];
    let root_size = opts.size_metric.node_size(root_node);
    let has_active_child = root_node.is_dir()
        && arena.children(opts.root).iter().any(|&c| {
            let cn = &arena[c];
            !cn.flags.contains(NodeFlags::DELETED) && opts.size_metric.node_size(cn) > 0
        });
    if root_size == 0 && !has_active_child {
        return Some(layout);
    }

    // Reserve reasonable initial capacity proportional to viewport area.
    let approx_tiles = ((opts.width as usize).saturating_mul(opts.height as usize) / 24).clamp(64, 65_536);
    layout.leaves.reserve(approx_tiles);
    layout.node_rects.reserve(approx_tiles);

    let root_rect = RectF64 {
        x: 0.0,
        y: 0.0,
        w: f64::from(opts.width),
        h: f64::from(opts.height),
    };

    let mut ctx = LayoutCtx {
        arena,
        opts,
        is_cancelled: &is_cancelled,
        layout: &mut layout,
        cancel_probe: 0,
        cancelled: false,
    };

    ctx.layout_node(
        opts.root,
        root_rect,
        CushionSurface::FLAT,
        opts.cushion.height.max(0.0),
        0,
    );

    if ctx.cancelled {
        None
    } else {
        Some(layout)
    }
}

#[derive(Debug, Clone, Copy)]
struct RectF64 {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl RectF64 {
    #[inline]
    fn to_treemap_rect(self, node: NodeId) -> TreemapRect {
        TreemapRect {
            node,
            x: self.x as f32,
            y: self.y as f32,
            width: self.w as f32,
            height: self.h as f32,
        }
    }
}

struct LayoutCtx<'a, F: Fn() -> bool> {
    arena: &'a TreeArena,
    opts: LayoutOptions,
    is_cancelled: &'a F,
    layout: &'a mut TreemapLayout,
    cancel_probe: u32,
    cancelled: bool,
}

impl<'a, F: Fn() -> bool> LayoutCtx<'a, F> {
    #[inline]
    fn check_cancelled(&mut self) -> bool {
        if self.cancelled {
            return true;
        }
        self.cancel_probe = self.cancel_probe.wrapping_add(1);
        if (self.cancel_probe & 0x3FF) == 0 && (self.is_cancelled)() {
            self.cancelled = true;
            return true;
        }
        false
    }

    fn layout_node(
        &mut self,
        node_id: NodeId,
        rect: RectF64,
        parent_surface: CushionSurface,
        ridge_height: f64,
        depth: u32,
    ) {
        if self.check_cancelled() || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }

        self.layout.nodes_visited += 1;
        let node = &self.arena[node_id];
        let tm_rect = rect.to_treemap_rect(node_id);
        self.layout.node_rects.insert(node_id, tm_rect);

        // Apply parabolic ridge for this node (skip root ridge at depth 0 so top-level folders
        // carry the primary cushions, matching WinDirStat's visual hierarchy — unless root itself
        // is a leaf file).
        let is_dir = node.is_dir();
        let surface = if depth == 0 && is_dir {
            parent_surface
        } else {
            parent_surface.with_ridge(
                rect.x,
                rect.x + rect.w,
                rect.y,
                rect.y + rect.h,
                ridge_height,
            )
        };

        let is_virtual = node.flags.contains(NodeFlags::VIRTUAL);
        if !is_dir || is_virtual {
            self.layout.leaves.push(CushionLeaf {
                rect: tm_rect,
                surface,
                ext_id: node.ext_id,
                is_collapsed_dir: false,
                is_virtual,
                is_dir_frame: false,
            });
            return;
        }

        let min_px = f64::from(self.opts.cushion.min_node_px.max(0.5));
        let children = self.arena.children(node_id);

        // Sub-pixel cutoff: do not subdivide directories smaller than `min_node_px` or empty dirs.
        if children.is_empty() || rect.w < min_px || rect.h < min_px || depth >= 128 {
            if !children.is_empty() {
                self.layout.collapsed_subtrees += 1;
            }
            self.layout.leaves.push(CushionLeaf {
                rect: tm_rect,
                surface,
                ext_id: self.dominant_ext_hint(node_id),
                is_collapsed_dir: true,
                is_virtual: false,
                is_dir_frame: false,
            });
            return;
        }

        // Optional directory border / padding mode.
        let pad = f64::from(self.opts.cushion.padding.max(0.0));
        let inner_rect = if pad > 0.0 && rect.w > pad * 2.0 + min_px && rect.h > pad * 2.0 + min_px {
            // Emit directory frame behind its children so padding pixels belong to `node_id`.
            self.layout.leaves.push(CushionLeaf {
                rect: tm_rect,
                surface,
                ext_id: ExtId::NONE,
                is_collapsed_dir: true,
                is_virtual: false,
                is_dir_frame: true,
            });
            RectF64 {
                x: rect.x + pad,
                y: rect.y + pad,
                w: rect.w - pad * 2.0,
                h: rect.h - pad * 2.0,
            }
        } else {
            rect
        };

        let next_ridge = if depth == 0 {
            ridge_height
        } else {
            ridge_height * self.opts.cushion.scale_factor.clamp(0.1, 0.99)
        };

        if self.opts.children_presorted {
            self.squarify_slice(node_id, children, inner_rect, surface, next_ridge, depth + 1);
        } else {
            // Tree was temporarily sorted by a non-size column (e.g. Name or Mtime): sort a local
            // copy of only the visited directory's non-zero children descending by SizeMetric.
            let metric = self.opts.size_metric;
            let mut sorted: Vec<NodeId> = children
                .iter()
                .copied()
                .filter(|&id| {
                    let n = &self.arena[id];
                    !n.flags.contains(NodeFlags::DELETED) && metric.node_size(n) > 0
                })
                .collect();
            sorted.sort_unstable_by(|&a, &b| {
                metric
                    .node_size(&self.arena[b])
                    .cmp(&metric.node_size(&self.arena[a]))
            });
            self.squarify_slice(node_id, &sorted, inner_rect, surface, next_ridge, depth + 1);
        }
    }

    /// Squarifies a descending-ordered child slice inside `bounds` (Bruls, Huizing & van Wijk).
    fn squarify_slice(
        &mut self,
        parent_id: NodeId,
        children: &[NodeId],
        bounds: RectF64,
        parent_surface: CushionSurface,
        child_ridge: f64,
        child_depth: u32,
    ) {
        let metric = self.opts.size_metric;
        let min_px = f64::from(self.opts.cushion.min_node_px.max(0.5));

        // Compute total positive size among active (non-deleted) children.
        // Fast path: when presorted and no child is marked DELETED, borrow the prefix slice with
        // zero allocations. If any child is DELETED, compact active children into a small Vec.
        let mut usable_len = 0usize;
        let mut total_size: u64 = 0;
        let mut has_deleted = false;
        if self.opts.children_presorted {
            for &child_id in children {
                let child_node = &self.arena[child_id];
                let sz = metric.node_size(child_node);
                if sz == 0 {
                    break;
                }
                if child_node.flags.contains(NodeFlags::DELETED) {
                    has_deleted = true;
                    continue;
                }
                total_size = total_size.saturating_add(sz);
                usable_len += 1;
            }
        } else {
            for &child_id in children {
                let child_node = &self.arena[child_id];
                if child_node.flags.contains(NodeFlags::DELETED) {
                    has_deleted = true;
                    continue;
                }
                let sz = metric.node_size(child_node);
                if sz > 0 {
                    total_size = total_size.saturating_add(sz);
                    usable_len += 1;
                }
            }
        }

        if usable_len == 0 || total_size == 0 {
            self.layout.leaves.push(CushionLeaf {
                rect: bounds.to_treemap_rect(parent_id),
                surface: parent_surface,
                ext_id: ExtId::NONE,
                is_collapsed_dir: true,
                is_virtual: false,
                is_dir_frame: false,
            });
            return;
        }

        let filtered_buf: Vec<NodeId>;
        let usable: &[NodeId] = if has_deleted {
            filtered_buf = children
                .iter()
                .copied()
                .filter(|&cid| {
                    let cn = &self.arena[cid];
                    !cn.flags.contains(NodeFlags::DELETED) && metric.node_size(cn) > 0
                })
                .collect();
            &filtered_buf
        } else {
            &children[..usable_len]
        };
        let mut rem = bounds;
        let mut rem_total = total_size as f64;
        let mut idx = 0usize;

        // Minimum single-item area below which remaining descending tail items are mathematically
        // guaranteed to have at least one side `< min_px` (since min(w, h) <= sqrt(area) < min_px).
        let min_item_area = min_px * min_px;

        // Reusable buffer for current row placements to avoid repeated allocations.
        let mut row_items: Vec<(NodeId, f64)> = Vec::with_capacity(16);

        while idx < usable.len() && rem.w > 1e-3 && rem.h > 1e-3 && rem_total > 0.0 {
            if self.check_cancelled() {
                return;
            }

            let rem_area = rem.w * rem.h;
            let scale = rem_area / rem_total;

            // Sub-pixel cutoff for remaining rectangle or remaining descending tail.
            let first_size = metric.node_size(&self.arena[usable[idx]]) as f64;
            let first_area = first_size * scale;
            let short_side = rem.w.min(rem.h);

            if short_side < min_px || first_area < min_item_area {
                // Collapse the entire remaining tail into one shaded tile owned by `parent_id`
                // so 100% of the canvas area is conserved in O(1) time.
                self.layout.collapsed_subtrees += 1;
                let tail_surface = parent_surface.with_ridge(
                    rem.x,
                    rem.x + rem.w,
                    rem.y,
                    rem.y + rem.h,
                    child_ridge * 0.5,
                );
                let tail_ext = self.ext_hint_for_node(usable[idx]);
                self.layout.leaves.push(CushionLeaf {
                    rect: rem.to_treemap_rect(parent_id),
                    surface: tail_surface,
                    ext_id: tail_ext,
                    is_collapsed_dir: true,
                    is_virtual: false,
                    is_dir_frame: false,
                });
                return;
            }

            // Greedily build a row along `short_side` while worst aspect ratio improves.
            row_items.clear();
            let mut row_sum_size = first_size;
            let mut row_sum_area = first_area;
            let row_max_area = first_area;
            let mut row_min_area = first_area;
            row_items.push((usable[idx], first_area));
            idx += 1;

            let mut cur_worst = worst_ratio(row_sum_area, row_max_area, row_min_area, short_side);

            while idx < usable.len() {
                let next_size = metric.node_size(&self.arena[usable[idx]]) as f64;
                let next_area = next_size * scale;
                if next_area < min_item_area {
                    break;
                }
                let candidate_sum = row_sum_area + next_area;
                let candidate_min = row_min_area.min(next_area);
                let candidate_worst =
                    worst_ratio(candidate_sum, row_max_area, candidate_min, short_side);

                if candidate_worst <= cur_worst {
                    row_items.push((usable[idx], next_area));
                    row_sum_size += next_size;
                    row_sum_area = candidate_sum;
                    row_min_area = candidate_min;
                    cur_worst = candidate_worst;
                    idx += 1;
                } else {
                    break;
                }
            }

            // Lay out `row_items` as a strip along the shorter side of `rem`.
            let horizontal_strip = rem.w <= rem.h; // strip spans full width `rem.w` at top of `rem`
            let strip_thickness = if idx == usable.len() {
                if horizontal_strip { rem.h } else { rem.w }
            } else {
                (row_sum_area / short_side).min(if horizontal_strip {
                    rem.h
                } else {
                    rem.w
                })
            };

            if strip_thickness <= 1e-4 {
                break;
            }

            if horizontal_strip {
                // Strip runs left-to-right across `rem.w`, with height `strip_thickness`.
                let mut cursor_x = rem.x;
                let max_x = rem.x + rem.w;
                let count = row_items.len();
                for (i, &(child_id, item_area)) in row_items.iter().enumerate() {
                    let item_w = if i + 1 == count {
                        (max_x - cursor_x).max(0.0)
                    } else {
                        (item_area / strip_thickness).min(max_x - cursor_x).max(0.0)
                    };
                    let child_rect = RectF64 {
                        x: cursor_x,
                        y: rem.y,
                        w: item_w,
                        h: strip_thickness,
                    };
                    cursor_x += item_w;
                    self.layout_node(
                        child_id,
                        child_rect,
                        parent_surface,
                        child_ridge,
                        child_depth,
                    );
                }
                rem.y += strip_thickness;
                rem.h = (rem.h - strip_thickness).max(0.0);
            } else {
                // Strip runs top-to-bottom across `rem.h`, with width `strip_thickness`.
                let mut cursor_y = rem.y;
                let max_y = rem.y + rem.h;
                let count = row_items.len();
                for (i, &(child_id, item_area)) in row_items.iter().enumerate() {
                    let item_h = if i + 1 == count {
                        (max_y - cursor_y).max(0.0)
                    } else {
                        (item_area / strip_thickness).min(max_y - cursor_y).max(0.0)
                    };
                    let child_rect = RectF64 {
                        x: rem.x,
                        y: cursor_y,
                        w: strip_thickness,
                        h: item_h,
                    };
                    cursor_y += item_h;
                    self.layout_node(
                        child_id,
                        child_rect,
                        parent_surface,
                        child_ridge,
                        child_depth,
                    );
                }
                rem.x += strip_thickness;
                rem.w = (rem.w - strip_thickness).max(0.0);
            }

            rem_total = (rem_total - row_sum_size).max(0.0);
        }
    }

    /// Picks a representative extension color hint from a collapsed directory's largest child
    /// (so homogeneous folders like a folder of tiny `.png` icons keep an intuitive color cue).
    fn dominant_ext_hint(&self, dir_id: NodeId) -> ExtId {
        let children = self.arena.children(dir_id);
        for &child_id in children.iter().take(4) {
            let child = &self.arena[child_id];
            if child.is_file() && !child.ext_id.is_none() {
                return child.ext_id;
            }
        }
        ExtId::NONE
    }

    fn ext_hint_for_node(&self, node_id: NodeId) -> ExtId {
        let node = &self.arena[node_id];
        if node.is_file() {
            node.ext_id
        } else {
            self.dominant_ext_hint(node_id)
        }
    }
}

/// Bruls, Huizing & van Wijk worst-aspect-ratio objective for a strip of width `w`.
///
/// Given sorted item areas with sum `s`, max `r_max`, and min `r_min`:
/// $$\text{worst} = \max\left(\frac{w^2 r_{\max}}{s^2},\; \frac{s^2}{w^2 r_{\min}}\right)$$
#[inline]
fn worst_ratio(sum_area: f64, max_area: f64, min_area: f64, side_len: f64) -> f64 {
    if sum_area <= 0.0 || min_area <= 0.0 || side_len <= 0.0 {
        return f64::INFINITY;
    }
    let w2 = side_len * side_len;
    let s2 = sum_area * sum_area;
    (w2 * max_area / s2).max(s2 / (w2 * min_area))
}
