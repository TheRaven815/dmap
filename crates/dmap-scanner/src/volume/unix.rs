use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use dmap_core::{DriveKind, FileSystemType, MftEligibility, Result, VolumeInfo};

/// Returns `true` when running as root (`geteuid() == 0`).
pub fn is_elevated() -> bool {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    unsafe { libc::geteuid() == 0 }
}

/// Discovers mounted filesystems on Unix-like systems.
pub fn discover_volumes() -> Result<Vec<VolumeInfo>> {
    let mut volumes = Vec::new();

    #[cfg(target_os = "linux")]
    {
        if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
            for line in contents.lines() {
                let mut parts = line.split_whitespace();
                let Some(device) = parts.next() else {
                    continue;
                };
                let Some(mount_raw) = parts.next() else {
                    continue;
                };
                let Some(fs_raw) = parts.next() else {
                    continue;
                };

                if is_pseudo_fs(fs_raw) {
                    continue;
                }

                let mount_path = PathBuf::from(unescape_mount_path(mount_raw));
                if let Some(info) = stat_mount(mount_path, device, fs_raw) {
                    volumes.push(info);
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let root = PathBuf::from("/");
        if let Some(info) = stat_mount(root, "/", "unknown") {
            volumes.push(info);
        }
    }

    volumes.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    Ok(volumes)
}

fn stat_mount(mount_point: PathBuf, device: &str, fs_raw: &str) -> Option<VolumeInfo> {
    let c_path = CString::new(mount_point.as_os_str().as_bytes()).ok()?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `vfs` is valid writable storage.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
    if rc != 0 {
        return None;
    }

    let frsize = if vfs.f_frsize > 0 {
        vfs.f_frsize as u64
    } else {
        vfs.f_bsize as u64
    };
    let total_bytes = (vfs.f_blocks as u64).saturating_mul(frsize);
    let free_bytes = (vfs.f_bfree as u64).saturating_mul(frsize);
    let available_bytes = (vfs.f_bavail as u64).saturating_mul(frsize);
    let cluster_size = frsize.min(u32::MAX as u64) as u32;

    let fs_type = FileSystemType::parse(fs_raw);
    let drive_kind = if matches!(fs_type, FileSystemType::Smb) || fs_raw.starts_with("nfs") {
        DriveKind::Network
    } else if matches!(fs_type, FileSystemType::Tmpfs) {
        DriveKind::RamDisk
    } else {
        DriveKind::Fixed
    };

    Some(VolumeInfo {
        mount_points: vec![mount_point.clone()],
        mount_point,
        volume_id: Some(device.to_string()),
        device_path: device.starts_with("/dev/").then(|| device.to_string()),
        label: String::new(),
        fs_type,
        drive_kind,
        total_bytes,
        free_bytes,
        available_bytes,
        cluster_size,
        mft_eligibility: MftEligibility::UnsupportedPlatform,
    })
}

#[cfg(target_os = "linux")]
fn is_pseudo_fs(fs: &str) -> bool {
    matches!(
        fs,
        "proc"
            | "sysfs"
            | "devpts"
            | "cgroup"
            | "cgroup2"
            | "pstore"
            | "securityfs"
            | "debugfs"
            | "tracefs"
            | "configfs"
            | "fusectl"
            | "mqueue"
            | "hugetlbfs"
            | "autofs"
            | "binfmt_misc"
            | "efivarfs"
    )
}

#[cfg(target_os = "linux")]
fn unescape_mount_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}
