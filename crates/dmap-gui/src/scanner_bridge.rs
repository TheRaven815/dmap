//! Background scan execution bridge keeping disk I/O and tree construction off the UI thread.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use dmap_core::{DmapError, NodeId};
use dmap_scanner::{ScanOptions, ScanProgress, ScanResult, scan_path};
use eframe::egui;

use crate::tree_model::compute_top_files;

/// Default number of largest files pre-indexed for the flat "En Büyük Dosyalar" view.
pub const TOP_FILES_LIMIT: usize = 1_000;

/// Payload returned from the background worker when a scan finishes.
pub struct CompletedScan {
    pub result: ScanResult,
    pub top_files: Vec<NodeId>,
}

/// Handle to an in-flight background scan owned by the GUI state.
pub struct ActiveScan {
    pub target: PathBuf,
    cancel: Arc<AtomicBool>,
    progress_rx: Receiver<ScanProgress>,
    result_rx: Receiver<std::result::Result<CompletedScan, DmapError>>,
    pub latest_progress: Option<ScanProgress>,
    pub cancelling: bool,
}

/// Result of polling [`ActiveScan::poll`] on a UI frame.
pub enum ScanPoll {
    Running,
    Finished(Box<std::result::Result<CompletedScan, DmapError>>),
}

impl ActiveScan {
    /// Spawns a background OS thread running [`scan_path`] and pre-computing top files.
    pub fn start(target: PathBuf, options: ScanOptions, ctx: egui::Context) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (progress_tx, progress_rx) = mpsc::channel::<ScanProgress>();
        let (result_tx, result_rx) =
            mpsc::channel::<std::result::Result<CompletedScan, DmapError>>();
        let target_worker = target.clone();
        let metric = options.sort_metric;

        // Forward progress updates while requesting a UI repaint for each snapshot.
        let (inner_progress_tx, inner_progress_rx) = mpsc::channel::<ScanProgress>();
        let ctx_progress = ctx.clone();
        thread::Builder::new()
            .name("dmap-gui-progress".to_string())
            .spawn(move || {
                while let Ok(p) = inner_progress_rx.recv() {
                    if progress_tx.send(p).is_err() {
                        break;
                    }
                    ctx_progress.request_repaint();
                }
            })
            .expect("failed to spawn progress forwarder thread");

        thread::Builder::new()
            .name("dmap-gui-scanner".to_string())
            .spawn(move || {
                let outcome = scan_path(
                    &target_worker,
                    &options,
                    Arc::clone(&cancel_worker),
                    Some(inner_progress_tx),
                )
                .map(|result| {
                    let top_files = compute_top_files(&result.arena, metric, TOP_FILES_LIMIT);
                    CompletedScan { result, top_files }
                });
                let _ = result_tx.send(outcome);
                ctx.request_repaint();
            })
            .expect("failed to spawn scanner worker thread");

        Self {
            target,
            cancel,
            progress_rx,
            result_rx,
            latest_progress: None,
            cancelling: false,
        }
    }

    /// Signals the background scan to abort immediately.
    pub fn request_cancel(&mut self) {
        self.cancelling = true;
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Drains any pending progress snapshots and checks whether the scan has finished.
    pub fn poll(&mut self) -> ScanPoll {
        while let Ok(p) = self.progress_rx.try_recv() {
            self.latest_progress = Some(p);
        }

        match self.result_rx.try_recv() {
            Ok(outcome) => ScanPoll::Finished(Box::new(outcome)),
            Err(TryRecvError::Empty) => ScanPoll::Running,
            Err(TryRecvError::Disconnected) => ScanPoll::Finished(Box::new(Err(DmapError::Io {
                path: None,
                source: std::io::Error::other(
                    "Tarama iş parçacığı beklenmedik biçimde sonlandı.",
                ),
            }))),
        }
    }
}

impl Drop for ActiveScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Drops a potentially large data structure on a detached background thread so the UI never stalls.
pub fn drop_in_background<T: Send + 'static>(value: T) {
    let _ = thread::Builder::new()
        .name("dmap-gui-drop".to_string())
        .spawn(move || drop(value));
}
