//! Squarified & Cushion Treemap layout and offscreen rendering engine for `dmap`.
//!
//! Combines:
//! - Bruls, Huizing & van Wijk's **Squarified Treemap** algorithm directly over [`dmap_core::TreeArena`]
//! - van Wijk & van de Wetering's **Cushion Shading** parabolic height-field model
//! - Sub-pixel cutoff collapsing for millisecond-scale layouts on multi-million-file trees
//! - Cached offscreen RGBA8 rasterization with a parallel $O(1)$ `NodeId` hit-testing buffer

pub mod cushion;
pub mod layout;
pub mod palette;
pub mod render;

pub use cushion::{CushionParams, CushionSurface};
pub use layout::{CushionLeaf, LayoutOptions, TreemapLayout, TreemapRect, compute_layout};
pub use palette::{
    ExtColorTable, Rgb, TreemapPalettePreset, extension_category, extension_rgb,
    extension_rgb_for_preset, virtual_node_rgb,
};
pub use render::{TreemapImage, TreemapRenderOptions, TreemapRenderStats, render_treemap};
