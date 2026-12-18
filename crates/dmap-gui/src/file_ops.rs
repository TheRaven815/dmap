//! OS-native file operations, critical system path safety guard, background batch deletion
//! worker (Recycle Bin & Permanent Delete), and background incremental subtree rescan worker.

use std::path::{Path, PathBuf};
use std::process::Command;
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

/// Moves a single file or directory to the OS Recycle Bin / Trash.
pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };

        // `SHFileOperationW` requires a double-NUL-terminated list of paths without `\\?\`.
        let raw_str = path.to_string_lossy();
        let cleaned = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
        let mut from_w: Vec<u16> = Path::new(cleaned).as_os_str().encode_wide().collect();
        from_w.push(0);
        from_w.push(0);

        // SAFETY: `SHFILEOPSTRUCTW` is zero-initialized and `from_w` is double-NUL-terminated.
        let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
        op.wFunc = FO_DELETE;
        op.pFrom = from_w.as_ptr();
        op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;

        let code = unsafe { SHFileOperationW(&mut op) };
        if code == 0 && op.fAnyOperationsAborted == 0 {
            Ok(())
        } else if op.fAnyOperationsAborted != 0 {
            Err("İşlem işletim sistemi tarafından iptal edildi.".to_string())
        } else {
            Err(describe_shfileop_error(code))
        }
    }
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

#[cfg(windows)]
fn describe_shfileop_error(code: i32) -> String {
    match code {
        2 => "Dosya veya klasör bulunamadı (zaten silinmiş olabilir).".to_string(),
        5 => "Erişim reddedildi (yönetici yetkisi gerekebilir veya dosya kilitli).".to_string(),
        32 | 33 => "Dosya başka bir işlem tarafından kullanılıyor.".to_string(),
        1223 => "İşlem iptal edildi.".to_string(),
        0x78 => "Güvenlik izinleri nedeniyle taşınamadı.".to_string(),
        0x402 => "Kaynak yol bulunamadı.".to_string(),
        other => format!("Geri Dönüşüm Kutusu'na taşınamadı (Win32 hata kodu: 0x{other:X})."),
    }
}

/// Permanently deletes a single file, symlink/junction, or directory tree from disk.
///
/// Never follows symlinks or Windows directory junctions into their targets.
pub fn delete_permanently(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "Dosya veya klasör diskte bulunamadı.".to_string(),
        std::io::ErrorKind::PermissionDenied => "Erişim reddedildi.".to_string(),
        _ => format!("Meta veri okunamadı: {e}"),
    })?;

    let ft = meta.file_type();
    if ft.is_symlink() || is_windows_reparse_point(&meta) {
        // Remove ONLY the link/junction itself, never traverse its target!
        let res = if meta.is_dir() {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        };
        return res.map_err(|e| format!("Bağlantı kaldırılamadı: {e}"));
    }

    if ft.is_dir() {
        if let Err(err) = std::fs::remove_dir_all(path) {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                // Retry once after clearing read-only attributes inside the subtree.
                clear_readonly_recursive(path);
                std::fs::remove_dir_all(path)
                    .map_err(|e2| format!("Klasör kalıcı olarak silinemedi: {e2}"))?;
            } else {
                return Err(format!("Klasör kalıcı olarak silinemedi: {err}"));
            }
        }
        Ok(())
    } else {
        if let Err(err) = std::fs::remove_file(path) {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                clear_readonly_single(path);
                std::fs::remove_file(path)
                    .map_err(|e2| format!("Dosya kalıcı olarak silinemedi: {e2}"))?;
            } else {
                return Err(format!("Dosya kalıcı olarak silinemedi: {err}"));
            }
        }
        Ok(())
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

fn clear_readonly_recursive(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        clear_readonly_single(&dir);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Ok(ft) = entry.file_type() {
                    if ft.is_symlink() {
                        continue;
                    }
                    if ft.is_dir() {
                        stack.push(p);
                    } else {
                        clear_readonly_single(&p);
                    }
                }
            }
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
        let targets: Vec<(NodeId, PathBuf)> = plan
            .deletable
            .iter()
            .map(|t| (t.node_id, t.full_path.clone()))
            .collect();
        let total = targets.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (progress_tx, progress_rx) = mpsc::channel::<DeleteProgress>();
        let (result_tx, result_rx) = mpsc::channel::<DeleteJobReport>();

        thread::Builder::new()
            .name("dmap-gui-delete".to_string())
            .spawn(move || {
                let started = Instant::now();
                let mut succeeded_nodes = Vec::with_capacity(targets.len());
                let mut failed = Vec::new();
                let mut cancelled = false;

                for (idx, (node_id, path)) in targets.into_iter().enumerate() {
                    if cancel_worker.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }

                    let _ = progress_tx.send(DeleteProgress {
                        completed: idx,
                        total,
                        current_path: path.to_string_lossy().into_owned(),
                        succeeded_so_far: succeeded_nodes.len(),
                        failed_so_far: failed.len(),
                    });
                    ctx.request_repaint();

                    let res = match mode {
                        DeleteMode::RecycleBin => move_to_recycle_bin(&path),
                        DeleteMode::Permanent => delete_permanently(&path),
                    };

                    match res {
                        Ok(()) => {
                            info!(path = %path.display(), ?mode, "Deleted item");
                            succeeded_nodes.push(node_id);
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
            latest_progress: DeleteProgress {
                completed: 0,
                total,
                current_path: String::new(),
                succeeded_so_far: 0,
                failed_so_far: 0,
            },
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
}
