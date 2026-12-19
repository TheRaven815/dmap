//! OS-native file operations, critical system path safety guard, background batch deletion
//! worker (Recycle Bin & Permanent Delete), and background incremental subtree rescan worker.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use dmap_core::{DmapError, NodeFlags, NodeId, SizeMetric, TreeArena};
use dmap_scanner::{ScanEngineKind, ScanOptions, ScanResult, scan_path};
use eframe::egui;
use tracing::{info, warn};

/// Deletion strategy selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    /// Safe default (`Delete`): moves items to OS Recycle Bin / Trash.
    RecycleBin,
    /// Irreversible deletion (`Shift + Delete`): permanently removes files/folders from disk.
    Permanent,
}

impl DeleteMode {
    pub const fn title_tr(self) -> &'static str {
        match self {
            Self::RecycleBin => "Geri Dönüşüm Kutusu'na Taşı",
            Self::Permanent => "Kalıcı Olarak Sil (Geri Alınamaz)",
        }
    }

    pub const fn action_button_tr(self) -> &'static str {
        match self {
            Self::RecycleBin => "Geri Dönüşüm Kutusu'na Taşı",
            Self::Permanent => "Kalıcı Olarak Sil",
        }
    }
}

/// Safety classification for a candidate deletion target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSafety {
    /// Normal user file or directory.
    Safe,
    /// Protected/sensitive system path or special link — requires explicit user acknowledgment.
    CriticalWarning { reason: String },
    /// Strictly blocked from deletion inside `dmap` to prevent catastrophic OS damage.
    Blocked { reason: String },
}

impl PathSafety {
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked { .. })
    }

    pub fn is_warning(&self) -> bool {
        matches!(self, Self::CriticalWarning { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Safe => None,
            Self::CriticalWarning { reason } | Self::Blocked { reason } => Some(reason.as_str()),
        }
    }
}

/// Classifies a node's path & attributes against critical OS protection rules.
pub fn classify_node_safety(arena: &TreeArena, node_id: NodeId) -> PathSafety {
    if node_id.is_none() || node_id.index() >= arena.len() {
        return PathSafety::Blocked {
            reason: "Geçersiz düğüm.".to_string(),
        };
    }

    let node = &arena[node_id];
    if node.flags.contains(NodeFlags::DELETED) {
        return PathSafety::Blocked {
            reason: "Bu öğe zaten silinmiş.".to_string(),
        };
    }
    if node.is_virtual() {
        return PathSafety::Blocked {
            reason: "Sanal/özet alan düğümleri ([Free Space], [Unknown / Reserved] vb.) silinemez."
                .to_string(),
        };
    }
    if node_id == arena.root() {
        return PathSafety::Blocked {
            reason: "Taranan kök dizin doğrudan silinemez.".to_string(),
        };
    }

    let full_path = arena.full_path_string(node_id);
    classify_path_str_safety(&full_path, node.flags)
}

/// Name of the synthetic folder that `$MFT` scans can create for NTFS system metadata
/// (mirrors `NTFS_METADATA_DIR_NAME` in the scanner's MFT tree builder).
const NTFS_METADATA_GROUP_NAME: &str = "[System / NTFS Metadata]";

/// Pure path-based safety classifier (exposed for deterministic cross-platform unit testing).
pub fn classify_path_str_safety(full_path: &str, flags: NodeFlags) -> PathSafety {
    let trimmed = full_path.trim();
    if trimmed.is_empty() {
        return PathSafety::Blocked {
            reason: "Boş yol silinemez.".to_string(),
        };
    }

    // Normalize slashes to `\` for case-insensitive Windows rule matching, and `/` for Unix.
    let norm_win = normalize_win_path(trimmed);

    // 0. Synthetic `[System / NTFS Metadata]` group from `$MFT` scans (e.g. in saved scan files):
    //    its paths do not exist on disk and its contents are file system internals.
    // (Checked on the raw path: the name itself contains `/`, which normalization rewrites.)
    if trimmed
        .to_ascii_lowercase()
        .contains(&NTFS_METADATA_GROUP_NAME.to_ascii_lowercase())
    {
        return PathSafety::Blocked {
            reason: "NTFS sistem meta verisi silinemez.".to_string(),
        };
    }

    // 1. Volume / drive roots & UNC share roots (`C:\`, `/`, `\\server\share`)
    if is_drive_or_fs_root(&norm_win, trimmed) {
        return PathSafety::Blocked {
            reason: "Sürücü veya dosya sistemi kök dizini silinemez.".to_string(),
        };
    }

    // 2. Windows critical root paths & NTFS metadata files
    if let Some(after_drive) = strip_windows_drive_prefix(&norm_win) {
        let lower = after_drive.to_ascii_lowercase();

        // NTFS system metadata directly under drive root (`$MFT`, `$LogFile`, `$Recycle.Bin`, ...)
        if !lower.contains('\\') && lower.starts_with('$') {
            return PathSafety::Blocked {
                reason: "NTFS sistem meta verisi ($MFT / $Recycle.Bin vb.) silinemez.".to_string(),
            };
        }

        const BLOCKED_EXACT_WIN: &[(&str, &str)] = &[
            ("windows", "Windows işletim sistemi dizini silinemez."),
            ("windows\\system32", "Windows\\System32 kritik sistem dizini silinemez."),
            ("windows\\syswow64", "Windows\\SysWOW64 kritik sistem dizini silinemez."),
            ("windows\\winsxs", "Windows\\WinSxS bileşen deposu silinemez."),
            ("windows\\boot", "Windows\\Boot önyükleme dizini silinemez."),
            ("program files", "Program Files sistem dizini doğrudan silinemez."),
            ("program files (x86)", "Program Files (x86) sistem dizini doğrudan silinemez."),
            ("programdata", "ProgramData sistem dizini doğrudan silinemez."),
            ("users", "Users kullanıcı ana dizini doğrudan silinemez."),
            ("recovery", "Windows Kurtarma (Recovery) dizini silinemez."),
            (
                "system volume information",
                "System Volume Information (Gölge Kopya / Geri Yükleme) silinemez.",
            ),
            ("pagefile.sys", "Windows sanal bellek dosyası (pagefile.sys) silinemez."),
            ("hiberfil.sys", "Windows hazırda bekletme dosyası (hiberfil.sys) silinemez."),
            ("swapfile.sys", "Windows takas dosyası (swapfile.sys) silinemez."),
            ("bootmgr", "Windows önyükleme yöneticisi (bootmgr) silinemez."),
            ("bootnxt", "Windows önyükleme dosyası (BOOTNXT) silinemez."),
        ];

        for &(blocked, reason) in BLOCKED_EXACT_WIN {
            if lower == blocked {
                return PathSafety::Blocked {
                    reason: reason.to_string(),
                };
            }
        }

        // Anything inside `System Volume Information` or `$Recycle.Bin` root metadata
        if lower.starts_with("system volume information\\") {
            return PathSafety::Blocked {
                reason: "System Volume Information içeriği doğrudan silinemez.".to_string(),
            };
        }

        // Warning-level paths inside critical Windows system hierarchies
        if lower.starts_with("windows\\") {
            return PathSafety::CriticalWarning {
                reason: "Bu öğe Windows sistem dizini içindedir; silmek sistemi kararsızlaştırabilir."
                    .to_string(),
            };
        }
        if lower.starts_with("program files\\") || lower.starts_with("program files (x86)\\") {
            return PathSafety::CriticalWarning {
                reason: "Bu öğe yüklü programlar (Program Files) dizinindedir; uygulamaları bozabilir."
                    .to_string(),
            };
        }
        if lower.starts_with("programdata\\") {
            return PathSafety::CriticalWarning {
                reason: "Bu öğe ProgramData içindedir; paylaşılan uygulama ayarlarını etkileyebilir."
                    .to_string(),
            };
        }
    } else if trimmed.starts_with('/') {
        // Unix critical top-level system directories
        let unix_norm = trimmed.trim_end_matches('/');
        const BLOCKED_EXACT_UNIX: &[&str] = &[
            "", "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/root", "/run",
            "/sbin", "/sys", "/usr", "/var", "/System", "/Library",
        ];
        if BLOCKED_EXACT_UNIX.contains(&unix_norm) {
            return PathSafety::Blocked {
                reason: "Kritik sistem dizini doğrudan silinemez.".to_string(),
            };
        }
        if unix_norm.starts_with("/System/")
            || unix_norm.starts_with("/usr/")
            || unix_norm.starts_with("/etc/")
            || unix_norm.starts_with("/boot/")
        {
            return PathSafety::CriticalWarning {
                reason: "Bu öğe kritik sistem dizini altındadır.".to_string(),
            };
        }
    }

    // 3. Attribute-based warnings
    if flags.contains(NodeFlags::SYSTEM) {
        return PathSafety::CriticalWarning {
            reason: "Bu öğe işletim sistemi tarafından 'Sistem (SYSTEM)' olarak işaretlenmiştir."
                .to_string(),
        };
    }
    if flags.contains(NodeFlags::REPARSE_POINT) {
        return PathSafety::CriticalWarning {
            reason: "Bu öğe bir sembolik bağlantı / kavşaktır (Reparse Point); yalnızca bağlantının kendisi kaldırılacaktır."
                .to_string(),
        };
    }
    if flags.contains(NodeFlags::HARD_LINK_DUP) {
        return PathSafety::CriticalWarning {
            reason: "Bu öğe bir sabit bağlantı (Hard Link) kopyasıdır; diğer bağlantılar durduğu sürece disk alanı boşalmayabilir."
                .to_string(),
        };
    }

    PathSafety::Safe
}

fn normalize_win_path(raw: &str) -> String {
    let mut s = raw.replace('/', "\\");
    // Strip extended-length prefix if present (`\\?\C:\...`)
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

fn strip_windows_drive_prefix(norm_win: &str) -> Option<&str> {
    let bytes = norm_win.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &norm_win[2..];
        Some(rest.trim_start_matches('\\'))
    } else {
        None
    }
}

fn is_drive_or_fs_root(norm_win: &str, raw: &str) -> bool {
    if raw == "/" {
        return true;
    }
    if let Some(after_drive) = strip_windows_drive_prefix(norm_win)
        && after_drive.is_empty()
    {
        return true;
    }
    // UNC root `\\server` or `\\server\share`
    if let Some(unc) = norm_win.strip_prefix(r"\\") {
        let parts = unc.split('\\').filter(|p| !p.is_empty()).count();
        if parts <= 2 {
            return true;
        }
    }
    false
}

/// Snapshot of a single target prepared for confirmation & background deletion.
#[derive(Debug, Clone)]
pub struct DeleteTargetItem {
    pub node_id: NodeId,
    pub name: String,
    pub full_path: PathBuf,
    pub is_dir: bool,
    pub allocated_size: u64,
    pub logical_size: u64,
    /// Total files inside this target (`1` for a file, `node.file_count` for a directory).
    pub file_count: u64,
    /// Total subdirectories inside this target (`0` for a file, `node.dir_count` for a directory).
    pub dir_count: u64,
    pub safety: PathSafety,
}

/// Complete, pre-validated deletion batch presented in the confirmation modal.
#[derive(Debug, Clone)]
pub struct DeleteBatchPlan {
    pub mode: DeleteMode,
    pub deletable: Vec<DeleteTargetItem>,
    pub blocked: Vec<DeleteTargetItem>,
    pub total_allocated_bytes: u64,
    pub total_logical_bytes: u64,
    pub total_files: u64,
    pub total_dirs: u64,
    pub has_warnings: bool,
}

impl DeleteBatchPlan {
    /// Builds a normalized, ancestor-deduplicated deletion plan from selected `NodeId`s.
    pub fn build(arena: &TreeArena, selected_ids: &[NodeId], mode: DeleteMode) -> Self {
        let mut raw_unique: Vec<NodeId> = Vec::with_capacity(selected_ids.len());
        for &id in selected_ids {
            if id.is_some() && id.index() < arena.len() && !raw_unique.contains(&id) {
                raw_unique.push(id);
            }
        }

        // First collect any blocked items explicitly selected (e.g. root or virtual nodes) so the
        // user gets clear feedback instead of silent no-op.
        let normalized_valid = arena.normalize_target_roots(&raw_unique);
        let mut items_to_inspect: Vec<NodeId> = normalized_valid.clone();
        for &id in &raw_unique {
            if !normalized_valid.contains(&id) {
                let safety = classify_node_safety(arena, id);
                if safety.is_blocked() && !items_to_inspect.contains(&id) {
                    items_to_inspect.push(id);
                }
            }
        }

        let mut deletable = Vec::new();
        let mut blocked = Vec::new();
        let mut total_allocated_bytes = 0u64;
        let mut total_logical_bytes = 0u64;
        let mut total_files = 0u64;
        let mut total_dirs = 0u64;
        let mut has_warnings = false;

        for id in items_to_inspect {
            let node = &arena[id];
            let safety = classify_node_safety(arena, id);
            let is_dir = node.is_dir();
            let file_count = if is_dir { u64::from(node.file_count) } else { 1 };
            let dir_count = if is_dir { u64::from(node.dir_count) } else { 0 };

            let item = DeleteTargetItem {
                node_id: id,
                name: arena.name(id).to_string(),
                full_path: arena.full_path(id),
                is_dir,
                allocated_size: node.allocated_size,
                logical_size: node.logical_size,
                file_count,
                dir_count,
                safety,
            };

            if item.safety.is_blocked() {
                blocked.push(item);
            } else {
                if item.safety.is_warning() {
                    has_warnings = true;
                }
                if !node.is_hard_link_dup() {
                    total_allocated_bytes =
                        total_allocated_bytes.saturating_add(item.allocated_size);
                    total_logical_bytes = total_logical_bytes.saturating_add(item.logical_size);
                }
                total_files = total_files.saturating_add(item.file_count);
                total_dirs = total_dirs.saturating_add(if is_dir {
                    item.dir_count.saturating_add(1)
                } else {
                    0
                });
                deletable.push(item);
            }
        }

        Self {
            mode,
            deletable,
            blocked,
            total_allocated_bytes,
            total_logical_bytes,
            total_files,
            total_dirs,
            has_warnings,
        }
    }
}

// ============================================================================
// OS-Native Shell & Explorer Actions
// ============================================================================

/// Opens the OS file manager and selects `path` (or opens it directly if it's a volume root).
pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let path_str = path.to_string_lossy();
        let norm = normalize_win_path(&path_str);
        let mut cmd = Command::new("explorer.exe");
        if is_drive_or_fs_root(&norm, &path_str) {
            cmd.arg(&*path_str);
        } else {
            // `raw_arg` prevents Rust from mangling `/select,"C:\My Folder\file.txt"`.
            let escaped = path_str.replace('"', "");
            cmd.raw_arg(format!("/select,\"{escaped}\""));
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Dosya Gezgini açılamadı: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Finder açılamadı: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Try the freedesktop `FileManager1.ShowItems` D-Bus call first (Nautilus, Dolphin,
        // Nemo, Caja, Thunar...), which opens the parent folder with the item selected. It is
        // done on a helper thread so a slow file-manager activation never blocks the UI.
        let owned = path.to_path_buf();
        thread::Builder::new()
            .name("dmap-reveal".to_string())
            .spawn(move || {
                if !linux_desktop::file_manager_call("ShowItems", &owned) {
                    let dir = if owned.is_dir() {
                        owned.as_path()
                    } else {
                        owned.parent().unwrap_or(&owned)
                    };
                    if let Err(e) = Command::new("xdg-open").arg(dir).status() {
                        warn!(error = %e, "xdg-open failed");
                    }
                }
            })
            .map(|_| ())
            .map_err(|e| format!("Dosya yöneticisi açılamadı: {e}"))
    }
}

/// Freedesktop (Linux/BSD desktop) integration helpers: `file://` URIs, D-Bus file manager
/// calls and Trash support via the common desktop CLI tools.
#[cfg(all(unix, not(target_os = "macos")))]
mod linux_desktop {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    /// Builds a percent-encoded `file://` URI (commas are encoded too, because `dbus-send`
    /// splits `array:string:` values on them).
    pub(super) fn file_uri(path: &Path) -> String {
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut uri = String::from("file://");
        for &b in abs.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                uri.push(b as char);
            } else {
                uri.push_str(&format!("%{b:02X}"));
            }
        }
        uri
    }

    /// Calls `org.freedesktop.FileManager1.<method>` (`ShowItems` / `ShowItemProperties`).
    /// Returns `true` when a file manager answered the call successfully.
    pub(super) fn file_manager_call(method: &str, path: &Path) -> bool {
        Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--reply-timeout=4000",
                "--dest=org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
            ])
            .arg(format!("org.freedesktop.FileManager1.{method}"))
            .arg(format!("array:string:{}", file_uri(path)))
            .arg("string:")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Moves `path` to the freedesktop Trash using whichever desktop tool is installed:
    /// `gio trash` (GNOME/GTK, most distros), `kioclient` (KDE) or `trash-put` (trash-cli).
    pub(super) fn move_to_trash(path: &Path) -> Result<(), String> {
        let attempts: [(&str, &[&str], bool); 4] = [
            ("gio", &["trash", "--"], false),
            ("kioclient6", &["move"], true),
            ("kioclient5", &["move"], true),
            ("trash-put", &["--"], false),
        ];
        let mut last_failure: Option<String> = None;
        for (program, args, kio_style) in attempts {
            let mut cmd = Command::new(program);
            cmd.args(args).arg(path);
            if kio_style {
                cmd.arg("trash:/");
            }
            match cmd.stdout(Stdio::null()).stderr(Stdio::piped()).output() {
                Ok(out) if out.status.success() && !path.exists() => return Ok(()),
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    last_failure = Some(if msg.is_empty() {
                        format!("{program} başarısız oldu ({})", out.status)
                    } else {
                        format!("{program}: {msg}")
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => last_failure = Some(format!("{program}: {e}")),
            }
        }
        Err(match last_failure {
            Some(reason) => format!("Çöp Kutusu'na taşınamadı: {reason}"),
            None => "Çöp Kutusu aracı bulunamadı (gio, kioclient veya trash-put gerekli); \
                     Kalıcı Silme kullanın."
                .to_string(),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::file_uri;
        use std::path::Path;

        #[test]
        fn encodes_file_uris() {
            assert_eq!(file_uri(Path::new("/home/u/a b,c")), "file:///home/u/a%20b%2Cc");
            assert_eq!(file_uri(Path::new("/tmp/ç")), "file:///tmp/%C3%A7");
        }
    }
}

/// Opens a native terminal / PowerShell window whose working directory is `path` (or its parent).
pub fn open_terminal_in_dir(path: &Path, is_dir: bool) -> Result<(), String> {
    let dir = if is_dir {
        path
    } else {
        path.parent().unwrap_or(path)
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

        // Prefer modern Windows Terminal (`wt.exe -d <dir>`) if installed.
        if Command::new("wt.exe").arg("-d").arg(dir).spawn().is_ok() {
            return Ok(());
        }
        // Fallback 1: PowerShell in a fresh visible console window.
        if Command::new("powershell.exe")
            .arg("-NoExit")
            .current_dir(dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        // Fallback 2: Classic cmd.exe.
        Command::new("cmd.exe")
            .arg("/K")
            .current_dir(dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Terminal açılamadı: {e}"))
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-a")
            .arg("Terminal")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Terminal açılamadı: {e}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Honour the user's `$TERMINAL` first, then common desktop terminals.
        let user_term = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty());
        let candidates = user_term.iter().map(String::as_str).chain([
            "x-terminal-emulator",
            "kgx",
            "ptyxis",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "mate-terminal",
            "lxterminal",
            "tilix",
            "alacritty",
            "kitty",
            "wezterm",
            "foot",
            "xterm",
        ]);
        for term in candidates {
            if Command::new(term).current_dir(dir).spawn().is_ok() {
                return Ok(());
            }
        }
        Err("Uygun bir sistem terminali bulunamadı.".to_string())
    }
}

/// Opens the native OS "Properties" dialog for `path` (modeless on Windows via `ShellExecuteExW`).
pub fn show_properties_dialog(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{
            SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;

        let verb_w: Vec<u16> = "properties\0".encode_utf16().collect();
        let file_w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();

        // SAFETY: `SHELLEXECUTEINFOW` is plain C POD; zeroed fields are valid defaults and both
        // UTF-16 buffers stay alive for the duration of `ShellExecuteExW`.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_INVOKEIDLIST;
        info.lpVerb = verb_w.as_ptr();
        info.lpFile = file_w.as_ptr();
        info.nShow = SW_SHOW;

        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok != 0 {
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            Err(format!("Özellikler penceresi açılamadı: {err}"))
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if linux_desktop::file_manager_call("ShowItemProperties", path) {
            Ok(())
        } else {
            Err("Dosya yöneticisi Özellikler penceresini açamadı \
                 (org.freedesktop.FileManager1 desteklenmiyor olabilir)."
                .to_string())
        }
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        let _ = path;
        Err("Yerel Özellikler penceresi bu platformda desteklenmiyor.".to_string())
    }
}

/// Copies one or more full paths to the system clipboard (newline-separated for multi-selection).
pub fn copy_paths_to_clipboard(ctx: &egui::Context, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    let sep = if cfg!(windows) { "\r\n" } else { "\n" };
    ctx.copy_text(paths.join(sep));
}

// ============================================================================
// Low-Level Safe Deletion Primitives
// ============================================================================

/// Error message used when the user stops a running deletion.
const CANCELLED_MSG: &str = "İşlem kullanıcı tarafından durduruldu.";

/// Windows Recycle Bin support through the shell's `IFileOperation` engine, which (unlike
/// `SHFileOperationW`) reports per-operation progress and can be aborted mid-way.
#[cfg(windows)]
mod shell_recycle {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use tracing::debug;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
        IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
        SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows_core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

    use super::{CANCELLED_MSG, RecycleProgress};

    /// Message shown when Windows would permanently delete an item instead of recycling it.
    pub(super) const TOO_BIG_MSG: &str = "Bu öğe Geri Dönüşüm Kutusu'na sığmıyor; Windows onu \
         kalıcı olarak silecekti. İşlem yapılmadı. Silmek istiyorsanız \"Kalıcı Sil\" kullanın.";

    /// Keeps COM initialized (single-threaded apartment) for the lifetime of the value.
    struct ComApartment {
        owned: bool,
    }

    impl ComApartment {
        fn enter() -> Self {
            // SAFETY: plain COM initialization on the current (worker) thread.
            let hr =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            Self { owned: hr.is_ok() }
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.owned {
                // SAFETY: balanced with the successful `CoInitializeEx` in `enter`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// How long the silent "move" stage is expected to take relative to the counting stage
    /// (measured on NTFS: ~3.1 s moving after ~2.7 s counting for 4 000 small files).
    const MOVE_TO_COUNT_RATIO: f64 = 1.2;

    #[implement(IFileOperationProgressSink)]
    struct ProgressSink {
        cancel: Arc<AtomicBool>,
        on_progress: RefCell<Box<dyn FnMut(RecycleProgress)>>,
        would_be_permanent: Rc<Cell<bool>>,
        item_error: Rc<Cell<Option<HRESULT>>>,
        /// Files + folders the last scan found in the item (counting-stage denominator).
        expected_entries: u64,
        counted: Cell<u64>,
        moving: Cell<bool>,
        started: Instant,
    }

    impl ProgressSink {
        fn check_cancel(&self) -> windows_core::Result<()> {
            if self.cancel.load(Ordering::Relaxed) {
                Err(COPYENGINE_E_USER_CANCELLED.into())
            } else {
                Ok(())
            }
        }
    }

    #[allow(non_snake_case)]
    impl IFileOperationProgressSink_Impl for ProgressSink_Impl {
        fn StartOperations(&self) -> windows_core::Result<()> {
            self.check_cancel()
        }
        fn FinishOperations(&self, _hr: HRESULT) -> windows_core::Result<()> {
            Ok(())
        }
        fn PreRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows_core::Result<()> {
            self.check_cancel()
        }
        fn PostRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }
        fn PreMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows_core::Result<()> {
            self.check_cancel()
        }
        fn PostMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }
        fn PreCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows_core::Result<()> {
            self.check_cancel()
        }
        fn PostCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }
        fn PreDeleteItem(&self, dwflags: u32, _: Ref<IShellItem>) -> windows_core::Result<()> {
            self.check_cancel()?;
            debug!(dwflags, "IFileOperation PreDeleteItem");
            // Without this flag the shell is about to destroy the item instead of recycling it
            // (e.g. larger than the Recycle Bin quota). Abort: the user asked for a recoverable
            // delete.
            if dwflags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) == 0 {
                self.would_be_permanent.set(true);
                return Err(COPYENGINE_E_USER_CANCELLED.into());
            }
            Ok(())
        }
        fn PostDeleteItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            hrdelete: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows_core::Result<()> {
            if hrdelete.is_err() && self.item_error.get().is_none() {
                self.item_error.set(Some(hrdelete));
            }
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
            self.check_cancel()
        }
        fn PostNewItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows_core::Result<()> {
            Ok(())
        }
        fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> windows_core::Result<()> {
            // Observed shell behaviour when recycling a folder: while it enumerates the tree it
            // calls `UpdateProgress(0, 0)` once per discovered entry; then it reports
            // `0/total`, stays silent while moving, and finishes with `total/total`.
            let event = if iworktotal == 0 {
                let counted = self.counted.get() + 1;
                self.counted.set(counted);
                let frac = counted as f64 / self.expected_entries.max(1) as f64;
                Some(RecycleProgress::Counting(frac.min(1.0) as f32))
            } else if iworksofar < iworktotal {
                (!self.moving.replace(true)).then(|| RecycleProgress::Moving {
                    expected: self.started.elapsed().mul_f64(MOVE_TO_COUNT_RATIO),
                })
            } else {
                Some(RecycleProgress::Done)
            };
            if let Some(event) = event {
                (self.on_progress.borrow_mut())(event);
            }
            self.check_cancel()
        }
        fn ResetTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> windows_core::Result<()> {
            Ok(())
        }
    }

    /// Moves `path` to the Recycle Bin, reporting progress (`0.0..=1.0`) through `on_progress`.
    /// Never deletes permanently: if Windows cannot recycle the item, nothing is done.
    pub(super) fn recycle(
        path: &Path,
        expected_entries: u64,
        cancel: &Arc<AtomicBool>,
        on_progress: impl FnMut(RecycleProgress) + 'static,
    ) -> Result<(), String> {
        let _com = ComApartment::enter();

        // The shell parser does not accept the `\\?\` verbatim prefix.
        let raw = path.to_string_lossy();
        let cleaned = raw.strip_prefix(r"\\?\").unwrap_or(&raw);

        let would_be_permanent = Rc::new(Cell::new(false));
        let item_error = Rc::new(Cell::new(None));
        let sink: IFileOperationProgressSink = ProgressSink {
            cancel: Arc::clone(cancel),
            on_progress: RefCell::new(Box::new(on_progress)),
            would_be_permanent: Rc::clone(&would_be_permanent),
            item_error: Rc::clone(&item_error),
            expected_entries,
            counted: Cell::new(0),
            moving: Cell::new(false),
            started: Instant::now(),
        }
        .into();

        let fail =
            |e: windows_core::Error| format!("Geri Dönüşüm Kutusu'na taşınamadı: {}", e.message());

        // SAFETY: standard COM calls on an STA thread; all interfaces are reference-counted.
        let (perform, aborted) = unsafe {
            let op: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(fail)?;
            op.SetOperationFlags(
                FOF_ALLOWUNDO
                    | FOFX_RECYCLEONDELETE
                    | FOF_NOCONFIRMATION
                    | FOF_SILENT
                    | FOF_NOERRORUI
                    // Backstop: if our own check in `PreDeleteItem` were bypassed, Windows asks
                    // before destroying an item instead of doing it silently.
                    | FOF_WANTNUKEWARNING
                    | FOFX_EARLYFAILURE,
            )
            .map_err(fail)?;
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(cleaned), None).map_err(fail)?;
            let cookie = op.Advise(&sink).map_err(fail)?;
            op.DeleteItem(&item, None).map_err(fail)?;
            let perform = op.PerformOperations();
            let aborted = op
                .GetAnyOperationsAborted()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let _ = op.Unadvise(cookie);
            (perform, aborted)
        };

        if would_be_permanent.get() {
            return Err(TOO_BIG_MSG.to_string());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_MSG.to_string());
        }
        if let Some(hr) = item_error.get() {
            return Err(fail(hr.into()));
        }
        perform.map_err(fail)?;
        if aborted || path.exists() {
            return Err("İşlem Windows tarafından iptal edildi.".to_string());
        }
        Ok(())
    }
}

/// Progress events reported while an item is moved to the Recycle Bin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RecycleProgress {
    /// Windows is enumerating the item; fraction of the expected entries counted so far.
    Counting(f32),
    /// Counting finished; Windows is moving the item and reports nothing until done.
    /// `expected` is an estimate of how long that takes.
    Moving { expected: Duration },
    /// The move finished.
    Done,
}

/// Moves a single file or directory to the OS Recycle Bin / Trash, reporting progress where
/// the platform exposes it. `expected_entries` is the item's file + folder count from the last
/// scan. Stops early when `cancel` is set (Windows: only while it is still counting).
pub fn move_to_recycle_bin(
    path: &Path,
    expected_entries: u64,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(RecycleProgress) + 'static,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        shell_recycle::recycle(path, expected_entries, cancel, on_progress)
    }
    #[cfg(not(windows))]
    {
        let _ = (expected_entries, cancel, on_progress);
        move_to_trash_platform(path)
    }
}

#[cfg(not(windows))]
fn move_to_trash_platform(path: &Path) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_desktop::move_to_trash(path)
    }
    #[cfg(target_os = "macos")]
    {
        // Finder's "delete" moves to the user's Trash.
        let script = format!(
            "tell application \"Finder\" to delete POSIX file \"{}\"",
            path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
        );
        match Command::new("osascript").arg("-e").arg(script).output() {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => Err(format!(
                "Çöp Kutusu'na taşınamadı: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => Err(format!("Çöp Kutusu'na taşınamadı: {e}")),
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        Err("Bu platformda Geri Dönüşüm Kutusu desteği etkin değil; Kalıcı Silme kullanın."
            .to_string())
    }
}

/// Permanently deletes a single file, symlink/junction, or directory tree from disk.
///
/// Never follows symlinks or Windows directory junctions into their targets.
#[cfg(test)]
pub fn delete_permanently(path: &Path) -> Result<(), String> {
    delete_permanently_with_progress(path, &AtomicBool::new(false), &mut || {})
}

/// Permanently deletes `path` entry by entry, calling `on_entry` after each removed file,
/// directory or link and stopping (with [`CANCELLED_MSG`]) as soon as `cancel` is set.
///
/// Never follows symlinks or Windows directory junctions into their targets.
pub fn delete_permanently_with_progress(
    path: &Path,
    cancel: &AtomicBool,
    on_entry: &mut dyn FnMut(),
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "Dosya veya klasör diskte bulunamadı.".to_string(),
        std::io::ErrorKind::PermissionDenied => "Erişim reddedildi.".to_string(),
        _ => format!("Meta veri okunamadı: {e}"),
    })?;

    if meta.is_dir() && !meta.file_type().is_symlink() && !is_windows_reparse_point(&meta) {
        remove_dir_contents(path, cancel, on_entry)?;
    }
    remove_single_entry(path, &meta)?;
    on_entry();
    Ok(())
}

/// Removes everything inside `dir` (depth-first) without removing `dir` itself.
fn remove_dir_contents(
    dir: &Path,
    cancel: &AtomicBool,
    on_entry: &mut dyn FnMut(),
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).or_else(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            clear_readonly_single(dir);
            std::fs::read_dir(dir)
        } else {
            Err(e)
        }
    });
    let entries = entries.map_err(|e| format!("Klasör okunamadı ({}): {e}", dir.display()))?;

    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED_MSG.to_string());
        }
        let entry = entry.map_err(|e| format!("Klasör okunamadı ({}): {e}", dir.display()))?;
        let child = entry.path();
        let meta = std::fs::symlink_metadata(&child)
            .map_err(|e| format!("Meta veri okunamadı ({}): {e}", child.display()))?;
        if meta.is_dir() && !meta.file_type().is_symlink() && !is_windows_reparse_point(&meta) {
            remove_dir_contents(&child, cancel, on_entry)?;
        }
        remove_single_entry(&child, &meta)?;
        on_entry();
    }
    Ok(())
}

/// Removes one file, empty directory, symlink or junction (never its target), retrying once
/// after clearing a read-only attribute.
fn remove_single_entry(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    let remove = || {
        if is_dir_like(meta) {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        }
    };
    match remove() {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            clear_readonly_single(path);
            if let Some(parent) = path.parent() {
                clear_readonly_single(parent);
            }
            remove().map_err(|e2| format!("Silinemedi ({}): {e2}", path.display()))
        }
        Err(err) => Err(format!("Silinemedi ({}): {err}", path.display())),
    }
}

#[cfg(windows)]
fn is_windows_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_windows_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// `true` for directories and for directory links (symlinks/junctions), which must be removed
/// with `remove_dir` on Windows.
#[cfg(windows)]
fn is_dir_like(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
    (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0
}

#[cfg(not(windows))]
fn is_dir_like(meta: &std::fs::Metadata) -> bool {
    meta.is_dir()
}

fn clear_readonly_single(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(windows)]
            #[allow(clippy::permissions_set_readonly_false)]
            {
                perms.set_readonly(false);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

// ============================================================================
// Background Batch Deletion Worker
// ============================================================================

/// Live progress snapshot emitted by [`ActiveDeleteJob`].
#[derive(Debug, Clone)]
pub struct DeleteProgress {
    pub completed: usize,
    pub total: usize,
    pub current_path: String,
    pub succeeded_so_far: usize,
    pub failed_so_far: usize,
    /// Overall progress `0.0..=1.0`, weighted by the number of files/folders in each target.
    pub fraction: f32,
    /// Files + folders processed so far (exact for permanent delete, estimated for recycling).
    pub entries_done: u64,
    /// Files + folders in the whole batch, as known from the last scan.
    pub entries_total: u64,
    pub stage: DeleteStage,
    /// Time-based extrapolation while Windows moves an item without reporting progress.
    pub eta: Option<DeleteEta>,
}

/// What the deletion worker is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteStage {
    /// Deleting entry by entry (permanent delete): exact counts.
    Deleting,
    /// Windows is counting the item's files before recycling it.
    Counting,
    /// Windows is moving the item to the Recycle Bin; no progress reports, cannot be stopped.
    Moving,
}

/// Linear time-based estimate from `from` to `to` (overall fractions) over `expected`.
#[derive(Debug, Clone, Copy)]
pub struct DeleteEta {
    pub started: Instant,
    pub expected: Duration,
    pub from: f32,
    pub to: f32,
}

/// Share of an item's progress bar given to Windows' counting stage when recycling.
const RECYCLE_COUNT_SHARE: f32 = 0.5;
/// An extrapolated stage never shows more than this share of its span before it really ends.
const ETA_MAX_SHARE: f32 = 0.9;

impl DeleteProgress {
    /// Fraction to draw now, extrapolating over time while Windows reports nothing.
    pub fn display_fraction(&self) -> f32 {
        match self.eta {
            Some(eta) => {
                let t = eta.started.elapsed().as_secs_f32() / eta.expected.as_secs_f32().max(0.1);
                eta.from + (eta.to - eta.from) * t.min(ETA_MAX_SHARE)
            }
            None => self.fraction,
        }
        .clamp(0.0, 1.0)
    }
}

/// Minimum delay between two progress messages sent to the UI.
const DELETE_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Builds weighted, throttled [`DeleteProgress`] snapshots for the deletion worker.
struct DeleteProgressEmitter {
    tx: mpsc::Sender<DeleteProgress>,
    ctx: egui::Context,
    snapshot: DeleteProgress,
    last_sent: Instant,
    done_weight: u64,
    current_weight: u64,
}

impl DeleteProgressEmitter {
    fn begin_item(
        &mut self,
        index: usize,
        path: &Path,
        weight: u64,
        succeeded: usize,
        failed: usize,
        stage: DeleteStage,
    ) {
        self.snapshot.completed = index;
        self.snapshot.current_path = path.to_string_lossy().into_owned();
        self.snapshot.succeeded_so_far = succeeded;
        self.snapshot.failed_so_far = failed;
        self.snapshot.stage = stage;
        self.snapshot.eta = None;
        self.current_weight = weight;
        self.emit(0.0, true);
    }

    /// Reports the fraction (`0.0..=1.0`) of the current item that is done.
    fn item_progress(&mut self, item_fraction: f32) {
        self.emit(item_fraction, false);
    }

    fn recycle_event(&mut self, event: RecycleProgress) {
        match event {
            RecycleProgress::Counting(f) => self.emit(f * RECYCLE_COUNT_SHARE, false),
            RecycleProgress::Moving { expected } => {
                self.snapshot.stage = DeleteStage::Moving;
                self.snapshot.eta = Some(DeleteEta {
                    started: Instant::now(),
                    expected,
                    from: self.overall_fraction(RECYCLE_COUNT_SHARE),
                    to: self.overall_fraction(1.0),
                });
                self.emit(RECYCLE_COUNT_SHARE, true);
            }
            RecycleProgress::Done => {
                self.snapshot.eta = None;
                self.emit(1.0, true);
            }
        }
    }

    fn overall_fraction(&self, item_fraction: f32) -> f32 {
        let total = self.snapshot.entries_total.max(1);
        let done = self.done_weight as f64
            + f64::from(item_fraction.clamp(0.0, 1.0)) * self.current_weight as f64;
        (done / total as f64).clamp(0.0, 1.0) as f32
    }

    fn end_item(&mut self) {
        self.done_weight = self.done_weight.saturating_add(self.current_weight);
        self.current_weight = 0;
    }

    fn emit(&mut self, item_fraction: f32, force: bool) {
        if !force && self.last_sent.elapsed() < DELETE_PROGRESS_INTERVAL {
            return;
        }
        let fraction = self.overall_fraction(item_fraction);
        self.snapshot.fraction = fraction;
        self.snapshot.entries_done =
            (f64::from(fraction) * self.snapshot.entries_total as f64).round() as u64;
        self.last_sent = Instant::now();
        let _ = self.tx.send(self.snapshot.clone());
        self.ctx.request_repaint();
    }
}

/// A single failure entry recorded during batch deletion.
#[derive(Debug, Clone)]
pub struct DeleteFailure {
    pub path: PathBuf,
    pub reason: String,
}

/// Final report emitted when [`ActiveDeleteJob`] finishes or is cancelled.
#[derive(Debug, Clone)]
pub struct DeleteJobReport {
    pub mode: DeleteMode,
    pub succeeded_nodes: Vec<NodeId>,
    pub failed: Vec<DeleteFailure>,
    pub cancelled: bool,
    pub elapsed: Duration,
}

/// Non-blocking handle to an in-flight batch deletion job on a background thread.
pub struct ActiveDeleteJob {
    pub mode: DeleteMode,
    cancel: Arc<AtomicBool>,
    progress_rx: Receiver<DeleteProgress>,
    result_rx: Receiver<DeleteJobReport>,
    pub latest_progress: DeleteProgress,
    pub cancelling: bool,
}

pub enum DeletePoll {
    Running,
    Finished(DeleteJobReport),
}

impl ActiveDeleteJob {
    pub fn start(plan: &DeleteBatchPlan, ctx: egui::Context) -> Self {
        let mode = plan.mode;
        // Each target is weighted by how many files/folders it holds (itself included), so the
        // bar moves in proportion to the real work instead of jumping once per selected item.
        let targets: Vec<(NodeId, PathBuf, u64)> = plan
            .deletable
            .iter()
            .map(|t| {
                let weight = t.file_count.saturating_add(t.dir_count).saturating_add(1);
                (t.node_id, t.full_path.clone(), weight)
            })
            .collect();
        let total = targets.len();
        let entries_total: u64 = targets.iter().map(|t| t.2).sum();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (progress_tx, progress_rx) = mpsc::channel::<DeleteProgress>();
        let (result_tx, result_rx) = mpsc::channel::<DeleteJobReport>();
        let initial_progress = DeleteProgress {
            completed: 0,
            total,
            current_path: String::new(),
            succeeded_so_far: 0,
            failed_so_far: 0,
            fraction: 0.0,
            entries_done: 0,
            entries_total,
            stage: if mode == DeleteMode::RecycleBin {
                DeleteStage::Counting
            } else {
                DeleteStage::Deleting
            },
            eta: None,
        };
        let worker_initial = initial_progress.clone();

        thread::Builder::new()
            .name("dmap-gui-delete".to_string())
            .spawn(move || {
                let started = Instant::now();
                let mut succeeded_nodes = Vec::with_capacity(targets.len());
                let mut failed = Vec::new();
                let mut cancelled = false;
                let emitter = Rc::new(RefCell::new(DeleteProgressEmitter {
                    tx: progress_tx,
                    ctx: ctx.clone(),
                    snapshot: worker_initial,
                    last_sent: Instant::now(),
                    done_weight: 0,
                    current_weight: 0,
                }));

                for (idx, (node_id, path, weight)) in targets.into_iter().enumerate() {
                    if cancel_worker.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }

                    emitter.borrow_mut().begin_item(
                        idx,
                        &path,
                        weight,
                        succeeded_nodes.len(),
                        failed.len(),
                        if mode == DeleteMode::RecycleBin {
                            DeleteStage::Counting
                        } else {
                            DeleteStage::Deleting
                        },
                    );

                    let res = match mode {
                        DeleteMode::RecycleBin => {
                            let sink_emitter = Rc::clone(&emitter);
                            move_to_recycle_bin(&path, weight, &cancel_worker, move |event| {
                                sink_emitter.borrow_mut().recycle_event(event);
                            })
                        }
                        DeleteMode::Permanent => {
                            let mut removed = 0u64;
                            delete_permanently_with_progress(&path, &cancel_worker, &mut || {
                                removed += 1;
                                let frac = (removed as f64 / weight as f64) as f32;
                                emitter.borrow_mut().item_progress(frac.min(1.0));
                            })
                        }
                    };
                    emitter.borrow_mut().end_item();

                    match res {
                        Ok(()) => {
                            info!(path = %path.display(), ?mode, "Deleted item");
                            succeeded_nodes.push(node_id);
                        }
                        Err(_) if cancel_worker.load(Ordering::Relaxed) => {
                            cancelled = true;
                            if !path.exists() {
                                succeeded_nodes.push(node_id);
                            } else if mode == DeleteMode::Permanent {
                                failed.push(DeleteFailure {
                                    path,
                                    reason: "Durduruldu; klasörün bir kısmı silinmiş olabilir."
                                        .to_string(),
                                });
                            }
                            break;
                        }
                        Err(reason) => {
                            warn!(path = %path.display(), ?mode, %reason, "Failed to delete item");
                            failed.push(DeleteFailure { path, reason });
                        }
                    }
                }

                let _ = result_tx.send(DeleteJobReport {
                    mode,
                    succeeded_nodes,
                    failed,
                    cancelled,
                    elapsed: started.elapsed(),
                });
                ctx.request_repaint();
            })
            .expect("failed to spawn batch deletion worker thread");

        Self {
            mode,
            cancel,
            progress_rx,
            result_rx,
            latest_progress: initial_progress,
            cancelling: false,
        }
    }

    pub fn request_cancel(&mut self) {
        self.cancelling = true;
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn poll(&mut self) -> DeletePoll {
        while let Ok(p) = self.progress_rx.try_recv() {
            self.latest_progress = p;
        }
        match self.result_rx.try_recv() {
            Ok(report) => DeletePoll::Finished(report),
            Err(TryRecvError::Empty) => DeletePoll::Running,
            Err(TryRecvError::Disconnected) => DeletePoll::Finished(DeleteJobReport {
                mode: self.mode,
                succeeded_nodes: Vec::new(),
                failed: vec![DeleteFailure {
                    path: PathBuf::new(),
                    reason: "Silme iş parçacığı beklenmedik biçimde sonlandı.".to_string(),
                }],
                cancelled: true,
                elapsed: Duration::ZERO,
            }),
        }
    }
}

impl Drop for ActiveDeleteJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ============================================================================
// Background Incremental Subtree Rescan Worker
// ============================================================================

/// Result of an incremental single-directory rescan.
pub struct SubtreeRescanOutcome {
    pub target_dir: NodeId,
    pub target_path: PathBuf,
    pub result: std::result::Result<ScanResult, DmapError>,
    pub elapsed: Duration,
}

/// Handle to an in-flight incremental subtree rescan job.
pub struct ActiveSubtreeRescan {
    pub target_dir: NodeId,
    pub target_path: PathBuf,
    cancel: Arc<AtomicBool>,
    result_rx: Receiver<SubtreeRescanOutcome>,
}

pub enum SubtreeRescanPoll {
    Running,
    Finished(Box<SubtreeRescanOutcome>),
}

impl ActiveSubtreeRescan {
    /// Spawns a parallel fallback scan strictly scoped to `target_path` so the full volume
    /// does not need to be re-read.
    pub fn start(
        target_dir: NodeId,
        target_path: PathBuf,
        sort_metric: SizeMetric,
        ctx: egui::Context,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (tx, result_rx) = mpsc::channel::<SubtreeRescanOutcome>();
        let path_worker = target_path.clone();

        thread::Builder::new()
            .name("dmap-gui-subtree-rescan".to_string())
            .spawn(move || {
                let started = Instant::now();
                let options = ScanOptions {
                    engine: ScanEngineKind::ParallelFallback,
                    sort_metric,
                    include_space_nodes: false,
                    include_ntfs_metadata: false,
                    ..ScanOptions::default()
                };
                let result = scan_path(&path_worker, &options, cancel_worker, None);
                let _ = tx.send(SubtreeRescanOutcome {
                    target_dir,
                    target_path: path_worker,
                    result,
                    elapsed: started.elapsed(),
                });
                ctx.request_repaint();
            })
            .expect("failed to spawn subtree rescan worker thread");

        Self {
            target_dir,
            target_path,
            cancel,
            result_rx,
        }
    }

    pub fn request_cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn poll(&mut self) -> SubtreeRescanPoll {
        match self.result_rx.try_recv() {
            Ok(outcome) => SubtreeRescanPoll::Finished(Box::new(outcome)),
            Err(TryRecvError::Empty) => SubtreeRescanPoll::Running,
            Err(TryRecvError::Disconnected) => {
                SubtreeRescanPoll::Finished(Box::new(SubtreeRescanOutcome {
                    target_dir: self.target_dir,
                    target_path: self.target_path.clone(),
                    result: Err(DmapError::ScanCancelled),
                    elapsed: Duration::ZERO,
                }))
            }
        }
    }
}

impl Drop for ActiveSubtreeRescan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmap_core::NodeInput;

    #[test]
    fn blocks_critical_os_paths_and_warns_on_subpaths() {
        assert!(classify_path_str_safety(r"C:\", NodeFlags::DIRECTORY).is_blocked());
        assert!(classify_path_str_safety(r"C:\Windows", NodeFlags::DIRECTORY).is_blocked());
        assert!(classify_path_str_safety(r"c:\windows\system32", NodeFlags::DIRECTORY).is_blocked());
        assert!(classify_path_str_safety(r"C:\Program Files", NodeFlags::DIRECTORY).is_blocked());
        assert!(
            classify_path_str_safety(r"C:\Program Files (x86)", NodeFlags::DIRECTORY).is_blocked()
        );
        assert!(classify_path_str_safety(r"C:\$MFT", NodeFlags::SYSTEM).is_blocked());
        assert!(classify_path_str_safety(r"C:\$Recycle.Bin", NodeFlags::DIRECTORY).is_blocked());
        assert!(classify_path_str_safety(r"C:\pagefile.sys", NodeFlags::SYSTEM).is_blocked());
        assert!(classify_path_str_safety("/", NodeFlags::DIRECTORY).is_blocked());
        assert!(classify_path_str_safety("/etc", NodeFlags::DIRECTORY).is_blocked());

        assert!(
            classify_path_str_safety(r"C:\Windows\Temp\cache.tmp", NodeFlags::empty()).is_warning()
        );
        assert!(
            classify_path_str_safety(r"C:\Program Files\MyApp\old.log", NodeFlags::empty())
                .is_warning()
        );
        assert!(
            classify_path_str_safety(r"C:\Users\Alice\link", NodeFlags::REPARSE_POINT).is_warning()
        );
        assert!(
            classify_path_str_safety(r"C:\Users\Alice\dup.bin", NodeFlags::HARD_LINK_DUP)
                .is_warning()
        );

        assert!(
            classify_path_str_safety(r"C:\[System / NTFS Metadata]", NodeFlags::SYSTEM)
                .is_blocked()
        );
        assert!(
            classify_path_str_safety(r"C:\[System / NTFS Metadata]\$Orphan_42", NodeFlags::empty())
                .is_blocked()
        );

        assert_eq!(
            classify_path_str_safety(r"C:\Users\Alice\Downloads\video.mp4", NodeFlags::empty()),
            PathSafety::Safe
        );
    }

    #[test]
    fn builds_normalized_batch_plan_separating_blocked_and_deduplicating_nested() {
        let mut arena = TreeArena::new();
        arena.set_path_separator('\\');
        let root = arena.add_root("C:\\", 0, NodeFlags::empty()).unwrap();
        let win = arena
            .add_node(NodeInput::dir(root, "Windows", 0, NodeFlags::empty()))
            .unwrap();
        let downloads = arena
            .add_node(NodeInput::dir(root, "Downloads", 0, NodeFlags::empty()))
            .unwrap();
        let movie = arena
            .add_node(NodeInput::file(
                downloads,
                "movie.mkv",
                50_000,
                53_248,
                0,
                NodeFlags::empty(),
            ))
            .unwrap();
        let _ = arena.aggregate(SizeMetric::Allocated);

        // Selecting Windows (blocked), Downloads, and Downloads\movie.mkv (nested under Downloads)
        let plan = DeleteBatchPlan::build(&arena, &[win, downloads, movie], DeleteMode::Permanent);
        assert_eq!(plan.blocked.len(), 1);
        assert_eq!(plan.blocked[0].node_id, win);
        assert_eq!(plan.deletable.len(), 1);
        assert_eq!(plan.deletable[0].node_id, downloads);
        assert_eq!(plan.total_allocated_bytes, 53_248);
        assert_eq!(plan.total_files, 1);
        assert_eq!(plan.total_dirs, 1);
    }

    #[test]
    fn permanently_deletes_temp_file_and_directory() {
        let base = std::env::temp_dir().join(format!(
            "dmap_file_ops_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let sub = base.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("sample.txt");
        std::fs::write(&file, b"hello dmap").unwrap();

        delete_permanently(&file).unwrap();
        assert!(!file.exists());

        delete_permanently(&base).unwrap();
        assert!(!base.exists());
    }

    fn unique_temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "dmap_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    /// Creates `dirs` subfolders with `files_per_dir` small files each; returns the entry count
    /// (files + subfolders + the base folder itself).
    fn make_tree(base: &Path, dirs: usize, files_per_dir: usize) -> u64 {
        for d in 0..dirs {
            let sub = base.join(format!("d{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..files_per_dir {
                std::fs::write(sub.join(format!("f{f}.txt")), b"dmap").unwrap();
            }
        }
        (dirs * files_per_dir + dirs + 1) as u64
    }

    #[test]
    fn permanent_delete_reports_every_entry() {
        let base = unique_temp_dir("perm_progress");
        let expected = make_tree(&base, 3, 5);
        let mut seen = 0u64;
        delete_permanently_with_progress(&base, &AtomicBool::new(false), &mut || seen += 1)
            .unwrap();
        assert!(!base.exists());
        assert_eq!(seen, expected);
    }

    #[test]
    fn permanent_delete_stops_when_cancelled() {
        let base = unique_temp_dir("perm_cancel");
        make_tree(&base, 4, 25);
        let cancel = AtomicBool::new(false);
        let mut seen = 0u64;
        let res = delete_permanently_with_progress(&base, &cancel, &mut || {
            seen += 1;
            if seen == 10 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(res.unwrap_err(), CANCELLED_MSG);
        assert!(
            base.exists(),
            "cancelled delete must leave the rest in place"
        );
        assert_eq!(seen, 10);
        delete_permanently(&base).unwrap();
    }

    /// Moves a generated folder into the real Recycle Bin. Ignored by default because it
    /// changes the machine's Recycle Bin; run with `cargo test -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "uses the real Windows Recycle Bin"]
    fn recycles_folder_with_counting_and_moving_events() {
        let base = unique_temp_dir("recycle_progress");
        let entries = make_tree(&base, 20, 200);
        let events = Rc::new(RefCell::new(Vec::<RecycleProgress>::new()));
        let sink_events = Rc::clone(&events);
        let cancel = Arc::new(AtomicBool::new(false));
        move_to_recycle_bin(&base, entries, &cancel, move |e| {
            sink_events.borrow_mut().push(e)
        })
        .unwrap();
        assert!(!base.exists());

        let events = events.borrow();
        let counting: Vec<f32> = events
            .iter()
            .filter_map(|e| match e {
                RecycleProgress::Counting(f) => Some(*f),
                _ => None,
            })
            .collect();
        eprintln!(
            "counting events: {}, last {:?}",
            counting.len(),
            counting.last()
        );
        assert!(
            counting.len() > 100,
            "expected per-entry counting callbacks"
        );
        assert!(counting.windows(2).all(|w| w[0] <= w[1]));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RecycleProgress::Moving { .. }))
        );
        assert_eq!(events.last(), Some(&RecycleProgress::Done));
    }

    /// Stopping while Windows is still counting must leave the folder untouched.
    #[cfg(windows)]
    #[test]
    #[ignore = "uses the real Windows Recycle Bin"]
    fn recycle_cancel_while_counting_keeps_folder() {
        let base = unique_temp_dir("recycle_cancel");
        let entries = make_tree(&base, 20, 200);
        let cancel = Arc::new(AtomicBool::new(false));
        let sink_cancel = Arc::clone(&cancel);
        let res = move_to_recycle_bin(&base, entries, &cancel, move |e| {
            if matches!(e, RecycleProgress::Counting(f) if f > 0.1) {
                sink_cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(res.unwrap_err(), CANCELLED_MSG);
        assert!(base.exists(), "folder must stay in place after cancel");
        assert_eq!(std::fs::read_dir(base.join("d19")).unwrap().count(), 200);
        delete_permanently(&base).unwrap();
    }
}
