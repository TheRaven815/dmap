//! Background GitHub Releases update check for the GUI.
//!
//! The network request runs on a short-lived worker thread so the UI never blocks; the result
//! is delivered over a channel and picked up by [`UpdateChecker::poll`] on the next frame.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use dmap_core::update::{ReleaseInfo, UpdateStatus, check_for_update};
use eframe::egui;
use tracing::{info, warn};

/// Current state of the update check, shown in the banner and in Settings → System.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: String,
    },
    Available(ReleaseInfo),
    Failed(String),
}

pub struct UpdateChecker {
    ctx: egui::Context,
    state: UpdateCheckState,
    rx: Option<Receiver<UpdateCheckState>>,
    /// `true` when the running check was started by the user (vs. the silent startup check).
    manual: bool,
}

impl UpdateChecker {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            ctx,
            state: UpdateCheckState::Idle,
            rx: None,
            manual: false,
        }
    }

    pub fn state(&self) -> &UpdateCheckState {
        &self.state
    }

    /// Starts a check unless one is already running.
    pub fn start(&mut self, manual: bool) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("dmap-update-check".into())
            .spawn(move || {
                let state = match check_for_update() {
                    Ok(UpdateStatus::UpToDate { latest }) => {
                        info!(%latest, "dmap is up to date");
                        UpdateCheckState::UpToDate { latest }
                    }
                    Ok(UpdateStatus::Available(release)) => {
                        info!(version = %release.version, "A newer dmap release is available");
                        UpdateCheckState::Available(release)
                    }
                    Err(err) => {
                        warn!(error = %err, "Update check failed");
                        UpdateCheckState::Failed(err.to_string())
                    }
                };
                let _ = tx.send(state);
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.rx = Some(rx);
                self.state = UpdateCheckState::Checking;
                self.manual = manual;
            }
            Err(err) => {
                self.state = UpdateCheckState::Failed(format!("thread spawn failed: {err}"));
            }
        }
    }

    /// Collects a finished result. Returns `Some(manual)` once, on the frame the check ends.
    pub fn poll(&mut self) -> Option<bool> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(state) => {
                self.state = state;
                self.rx = None;
                Some(self.manual)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.state = UpdateCheckState::Failed("update check thread stopped".into());
                self.rx = None;
                Some(self.manual)
            }
        }
    }
}
