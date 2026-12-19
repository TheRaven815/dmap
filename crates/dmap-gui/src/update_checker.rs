//! Background GitHub Releases update check for the GUI.
//!
//! The network request runs on a short-lived worker thread so the UI never blocks; the result
//! is delivered over a channel and picked up by [`UpdateChecker::poll`] on the next frame.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use dmap_core::update::{ReleaseInfo, UpdateStatus, check_for_update, download_installer};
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

/// Progress of the in-app "download installer → install → relaunch" flow.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum InstallState {
    #[default]
    Idle,
    Downloading {
        downloaded: u64,
        total: u64,
    },
    /// The verified installer is on disk and ready to run.
    Ready(PathBuf),
    Failed(String),
}

#[derive(Default)]
struct InstallShared {
    /// Release version the state belongs to.
    version: String,
    state: InstallState,
}

/// Downloads the release installer in the background and launches it on request.
pub struct UpdateInstaller {
    ctx: egui::Context,
    shared: Arc<Mutex<InstallShared>>,
}

impl UpdateInstaller {
    pub fn new(ctx: egui::Context) -> Self {
        // Remove installers left over from a previous update (ignored if still in use).
        if self_update_supported() {
            let _ = std::fs::remove_dir_all(download_dir());
        }
        Self {
            ctx,
            shared: Arc::default(),
        }
    }

    /// `true` when this build can update itself to `release` (installed copy on Windows and
    /// the release ships an installer). Portable copies fall back to the release page.
    pub fn can_self_update(release: &ReleaseInfo) -> bool {
        release.installer.is_some() && self_update_supported()
    }

    /// Current state for `release`; a download of a different version counts as `Idle`.
    pub fn state_for(&self, release: &ReleaseInfo) -> InstallState {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if shared.version == release.version {
            shared.state.clone()
        } else {
            InstallState::Idle
        }
    }

    /// Starts downloading the installer of `release` unless a download is already running.
    pub fn start_download(&mut self, release: &ReleaseInfo) {
        {
            let mut shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(shared.state, InstallState::Downloading { .. }) {
                return;
            }
            shared.version = release.version.clone();
            shared.state = InstallState::Downloading {
                downloaded: 0,
                total: release.installer.as_ref().map_or(0, |a| a.size),
            };
        }

        let release = release.clone();
        let shared = Arc::clone(&self.shared);
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("dmap-update-download".into())
            .spawn(move || {
                let mut last_permille = u64::MAX;
                let mut progress = |downloaded: u64, total: u64| {
                    let permille = (downloaded * 1000).checked_div(total).unwrap_or(0);
                    if permille == last_permille {
                        return;
                    }
                    last_permille = permille;
                    shared.lock().unwrap_or_else(|e| e.into_inner()).state =
                        InstallState::Downloading { downloaded, total };
                    ctx.request_repaint();
                };
                let result = download_installer(&release, &download_dir(), &mut progress);
                let state = match result {
                    Ok(path) => {
                        info!(path = %path.display(), "Update installer downloaded and verified");
                        InstallState::Ready(path)
                    }
                    Err(err) => {
                        warn!(error = %err, "Update download failed");
                        InstallState::Failed(err.to_string())
                    }
                };
                shared.lock().unwrap_or_else(|e| e.into_inner()).state = state;
                ctx.request_repaint();
            });
        if let Err(err) = spawned {
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).state =
                InstallState::Failed(format!("thread spawn failed: {err}"));
        }
    }

    /// Runs the downloaded installer silently; it closes dmap if needed, installs the update and
    /// starts dmap again. The caller should close the window once this returns `Ok`.
    pub fn launch_installer(&self, installer: &Path) -> Result<(), String> {
        launch_installer(installer)
    }
}

fn download_dir() -> PathBuf {
    std::env::temp_dir().join("dmap-update")
}

/// Self-update works only for copies installed by the Inno Setup installer, which leaves its
/// `unins*.exe` next to `dmap-gui.exe`.
fn self_update_supported() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("unins") && name.ends_with(".exe")
        })
    })
}

/// Arguments understood by `packaging/dmap.iss`: a silent install with a progress window that
/// closes running dmap instances and starts dmap again when finished (`/RELAUNCH=1`).
const INSTALLER_ARGS: &str = "/SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /RELAUNCH=1";

#[cfg(windows)]
fn launch_installer(installer: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // ShellExecute (rather than CreateProcess) lets Windows show the UAC prompt when the
    // existing installation is per-machine and needs elevation.
    let verb_w: Vec<u16> = "open\0".encode_utf16().collect();
    let file_w: Vec<u16> = installer.as_os_str().encode_wide().chain(Some(0)).collect();
    let params_w: Vec<u16> = INSTALLER_ARGS.encode_utf16().chain(Some(0)).collect();

    // SAFETY: All pointers are NUL-terminated UTF-16 buffers valid for the duration of the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code > 32 {
        info!(installer = %installer.display(), "Update installer started");
        Ok(())
    } else if code == 5 {
        Err("Kurulum için yönetici izni verilmedi.".to_string())
    } else {
        Err(format!("Kurulum başlatılamadı (kod: {code})."))
    }
}

#[cfg(not(windows))]
fn launch_installer(_installer: &Path) -> Result<(), String> {
    Err("Uygulama içi güncelleme yalnızca Windows üzerinde desteklenir.".to_string())
}
