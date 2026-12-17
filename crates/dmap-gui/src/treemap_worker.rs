//! Asynchronous offscreen Cushion Treemap worker and `egui::TextureHandle` cache.
//!
//! Renders the RGBA pixel buffer and $O(1)$ `NodeId` hit buffer on a dedicated background thread,
//! regenerating only when viewport dimensions, zoom root, size metric, extension filter, theme
//! background, or cushion shading settings change — never on pointer hover or selection changes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::thread;

use dmap_core::{ExtId, NodeId, SizeMetric, TreeArena};
use dmap_treemap::{
    CushionParams, TreemapImage, TreemapPalettePreset, TreemapRenderOptions, render_treemap,
};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

/// Complete cache key determining whether an offscreen Treemap render must be regenerated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreemapCacheKey {
    pub scan_revision: u64,
    pub root: NodeId,
    pub width: u32,
    pub height: u32,
    pub size_metric: SizeMetric,
    pub children_presorted: bool,
    pub palette: TreemapPalettePreset,
    pub highlight_ext: Option<ExtId>,
    pub background_rgb: [u8; 3],
    pub cushion_key: [u32; 9],
}

impl TreemapCacheKey {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        scan_revision: u64,
        root: NodeId,
        width: u32,
        height: u32,
        size_metric: SizeMetric,
        children_presorted: bool,
        palette: TreemapPalettePreset,
        highlight_ext: Option<ExtId>,
        background_rgb: [u8; 3],
        cushion: CushionParams,
    ) -> Self {
        Self {
            scan_revision,
            root,
            width,
            height,
            size_metric,
            children_presorted,
            palette,
            highlight_ext,
            background_rgb,
            cushion_key: cushion.cache_key(),
        }
    }
}

struct RenderJob {
    generation: u64,
    key: TreemapCacheKey,
    arena: Arc<RwLock<TreeArena>>,
    opts: TreemapRenderOptions,
}

struct CompletedRender {
    generation: u64,
    key: TreemapCacheKey,
    image: TreemapImage,
}

/// Persistent background renderer & GPU texture cache for the Cushion Treemap viewport.
pub struct TreemapCache {
    job_tx: Sender<RenderJob>,
    result_rx: Receiver<CompletedRender>,
    latest_generation: Arc<AtomicU64>,
    requested_key: Option<TreemapCacheKey>,
    rendered_key: Option<TreemapCacheKey>,
    image: Option<TreemapImage>,
    texture: Option<TextureHandle>,
    is_rendering: bool,
}

impl TreemapCache {
    /// Spawns the dedicated background Treemap render thread tied to `ctx` for repaint wakeup.
    pub fn new(ctx: egui::Context) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<RenderJob>();
        let (result_tx, result_rx) = mpsc::channel::<CompletedRender>();
        let latest_generation = Arc::new(AtomicU64::new(0));
        let worker_gen = Arc::clone(&latest_generation);

        thread::Builder::new()
            .name("dmap-gui-treemap".to_string())
            .spawn(move || {
                while let Ok(mut job) = job_rx.recv() {
                    // Coalesce burst requests (e.g. live window resize) by taking only the latest job.
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }

                    if worker_gen.load(Ordering::Acquire) != job.generation {
                        continue;
                    }

                    let arena_guard = match job.arena.read() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };

                    let rendered = render_treemap(&arena_guard, job.opts, || {
                        worker_gen.load(Ordering::Relaxed) != job.generation
                    });
                    drop(arena_guard);

                    if let Some(image) = rendered
                        && worker_gen.load(Ordering::Acquire) == job.generation
                    {
                        if result_tx
                            .send(CompletedRender {
                                generation: job.generation,
                                key: job.key,
                                image,
                            })
                            .is_err()
                        {
                            break;
                        }
                        ctx.request_repaint();
                    }
                }
            })
            .expect("failed to spawn treemap render worker");

        Self {
            job_tx,
            result_rx,
            latest_generation,
            requested_key: None,
            rendered_key: None,
            image: None,
            texture: None,
            is_rendering: false,
        }
    }

    /// Cancels any in-flight background render promptly so a writer can acquire the arena lock
    /// without waiting for a stale frame to finish.
    pub fn abort_in_flight(&mut self) {
        self.latest_generation.fetch_add(1, Ordering::AcqRel);
        self.is_rendering = false;
        self.requested_key = None;
    }

    /// Clears cached image & GPU texture (e.g., when starting a brand-new scan).
    pub fn clear(&mut self) {
        self.abort_in_flight();
        self.rendered_key = None;
        self.image = None;
        self.texture = None;
    }

    /// Polls completed background renders and uploads the freshest RGBA buffer to the GPU texture.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut newest: Option<CompletedRender> = None;
        while let Ok(done) = self.result_rx.try_recv() {
            newest = Some(done);
        }

        if let Some(done) = newest {
            let current_gen = self.latest_generation.load(Ordering::Acquire);
            if done.generation == current_gen || self.image.is_none() {
                let color_image = ColorImage::from_rgba_unmultiplied(
                    [done.image.width as usize, done.image.height as usize],
                    &done.image.rgba,
                );
                match self.texture.as_mut() {
                    Some(tex) => tex.set(color_image, TextureOptions::NEAREST),
                    None => {
                        self.texture = Some(ctx.load_texture(
                            "dmap_cushion_treemap",
                            color_image,
                            TextureOptions::NEAREST,
                        ));
                    }
                }
                self.rendered_key = Some(done.key);
                self.image = Some(done.image);
                if self.rendered_key == self.requested_key {
                    self.is_rendering = false;
                }
            }
        }
    }

    /// Schedules an offscreen render if `key` differs from the currently requested cache key.
    pub fn ensure_rendered(
        &mut self,
        key: TreemapCacheKey,
        arena: &Arc<RwLock<TreeArena>>,
        opts: TreemapRenderOptions,
    ) {
        if self.requested_key == Some(key) {
            return;
        }
        let generation = self.latest_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.requested_key = Some(key);
        self.is_rendering = true;
        let _ = self.job_tx.send(RenderJob {
            generation,
            key,
            arena: Arc::clone(arena),
            opts,
        });
    }

    #[inline]
    pub fn texture(&self) -> Option<&TextureHandle> {
        self.texture.as_ref()
    }

    #[inline]
    pub fn image(&self) -> Option<&TreemapImage> {
        self.image.as_ref()
    }

    #[inline]
    pub fn is_rendering(&self) -> bool {
        self.is_rendering
    }
}

impl Drop for TreemapCache {
    fn drop(&mut self) {
        self.latest_generation.fetch_add(1, Ordering::AcqRel);
    }
}
