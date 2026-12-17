//! Debounced, cooperatively-cancelled background search worker for `dmap-gui`.
//!
//! Keeps multi-criteria search (Substring / Wildcard / Regex + Size / Kind / Extension / Date)
//! completely off the UI thread so typing stays lag-free even on multi-million-node scans.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use dmap_core::{SearchFilter, SearchOutcome, TreeArena, execute_search};
use eframe::egui;

/// Default debounce delay while the user is actively typing.
const DEBOUNCE_DURATION: Duration = Duration::from_millis(120);

struct SearchJob {
    generation: u64,
    arena: Arc<RwLock<TreeArena>>,
    filter: SearchFilter,
}

struct SearchReply {
    generation: u64,
    result: std::result::Result<SearchOutcome, String>,
}

struct PendingDispatch {
    deadline: Instant,
    arena: Arc<RwLock<TreeArena>>,
    filter: SearchFilter,
}

/// Manages debounced background search execution and caches the latest results for the UI.
pub struct SearchWorker {
    generation: Arc<AtomicU64>,
    job_tx: Sender<SearchJob>,
    reply_rx: Receiver<SearchReply>,
    pending: Option<PendingDispatch>,
    in_flight_gen: Option<u64>,
    latest_outcome: Option<SearchOutcome>,
    latest_error: Option<String>,
}

impl SearchWorker {
    /// Spawns the persistent background search thread.
    pub fn new(ctx: egui::Context) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let worker_gen = Arc::clone(&generation);
        let (job_tx, job_rx) = mpsc::channel::<SearchJob>();
        let (reply_tx, reply_rx) = mpsc::channel::<SearchReply>();

        thread::Builder::new()
            .name("dmap-gui-search".to_string())
            .spawn(move || {
                while let Ok(mut job) = job_rx.recv() {
                    // Coalesce burst jobs so we always run only the newest query.
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }

                    let job_gen = job.generation;
                    if worker_gen.load(Ordering::Relaxed) != job_gen {
                        continue;
                    }

                    let outcome_res = {
                        let guard = job.arena.read().unwrap_or_else(|e| e.into_inner());
                        execute_search(&guard, &job.filter, || {
                            worker_gen.load(Ordering::Relaxed) != job_gen
                        })
                    };

                    if worker_gen.load(Ordering::Relaxed) != job_gen {
                        continue;
                    }

                    match outcome_res {
                        Ok(Some(outcome)) => {
                            if reply_tx
                                .send(SearchReply {
                                    generation: job_gen,
                                    result: Ok(outcome),
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                        Ok(None) => {
                            // Cooperatively cancelled by a newer generation.
                        }
                        Err(err_msg) => {
                            if reply_tx
                                .send(SearchReply {
                                    generation: job_gen,
                                    result: Err(err_msg),
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            })
            .expect("failed to spawn search worker thread");

        Self {
            generation,
            job_tx,
            reply_rx,
            pending: None,
            in_flight_gen: None,
            latest_outcome: None,
            latest_error: None,
        }
    }

    /// Schedules a search over `arena`.
    ///
    /// - When `immediate` is `false`, applies a 120 ms debounce so rapid keystrokes coalesce.
    /// - When `immediate` is `true`, dispatches immediately (e.g. Enter key or filter toggle).
    pub fn schedule(
        &mut self,
        arena: Arc<RwLock<TreeArena>>,
        filter: SearchFilter,
        immediate: bool,
        ctx: &egui::Context,
    ) {
        if !filter.is_active() {
            self.clear();
            return;
        }

        if immediate {
            self.pending = None;
            self.dispatch_now(arena, filter);
        } else {
            // Cancel any stale running search immediately so it doesn't waste CPU.
            self.generation.fetch_add(1, Ordering::Relaxed);
            self.in_flight_gen = None;
            self.pending = Some(PendingDispatch {
                deadline: Instant::now() + DEBOUNCE_DURATION,
                arena,
                filter,
            });
            ctx.request_repaint_after(DEBOUNCE_DURATION + Duration::from_millis(5));
        }
    }

    /// Aborts any active background search so an `RwLock::write()` on `TreeArena` will not wait.
    pub fn abort_in_flight(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.in_flight_gen = None;
        self.pending = None;
    }

    /// Clears all pending and cached search state.
    pub fn clear(&mut self) {
        self.abort_in_flight();
        self.latest_outcome = None;
        self.latest_error = None;
    }

    /// Dispatches due debounced searches and polls completed background results.
    ///
    /// Returns `true` if `latest_outcome` or `latest_error` changed on this frame.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut updated = false;

        if let Some(pending) = self.pending.take() {
            let now = Instant::now();
            if now >= pending.deadline {
                self.dispatch_now(pending.arena, pending.filter);
            } else {
                let remaining = pending.deadline.saturating_duration_since(now);
                self.pending = Some(pending);
                ctx.request_repaint_after(remaining + Duration::from_millis(5));
            }
        }

        let current_gen = self.generation.load(Ordering::Relaxed);
        while let Ok(reply) = self.reply_rx.try_recv() {
            if reply.generation != current_gen {
                continue;
            }
            self.in_flight_gen = None;
            match reply.result {
                Ok(outcome) => {
                    self.latest_outcome = Some(outcome);
                    self.latest_error = None;
                }
                Err(msg) => {
                    self.latest_outcome = None;
                    self.latest_error = Some(msg);
                }
            }
            updated = true;
        }

        updated
    }

    #[inline]
    pub fn is_busy(&self) -> bool {
        self.pending.is_some() || self.in_flight_gen.is_some()
    }

    #[inline]
    pub fn outcome(&self) -> Option<&SearchOutcome> {
        self.latest_outcome.as_ref()
    }

    #[inline]
    pub fn outcome_mut(&mut self) -> Option<&mut SearchOutcome> {
        self.latest_outcome.as_mut()
    }

    #[inline]
    pub fn error(&self) -> Option<&str> {
        self.latest_error.as_deref()
    }

    fn dispatch_now(&mut self, arena: Arc<RwLock<TreeArena>>, filter: SearchFilter) {
        let next_gen = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.in_flight_gen = Some(next_gen);
        let _ = self.job_tx.send(SearchJob {
            generation: next_gen,
            arena,
            filter,
        });
    }
}
