use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use dmap_core::{DmapError, DriveKind, FileSystemType, MftEligibility, Result, VolumeInfo};
use tracing::debug;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDiskFreeSpaceW,
    GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    GetVolumePathNamesForVolumeNameW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};

/// Checks whether the current Windows process token is elevated (Administrator).
pub fn is_elevated() -> bool {
    // SAFETY: Standard Win32 token query on current process pseudo-handle.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }

        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut return_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut return_len,
        );
        CloseHandle(token);

        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Enumerates local volumes (including mount points and volume GUIDs) and logical/network drives.
pub fn discover_volumes() -> Result<Vec<VolumeInfo>> {
    let elevated = is_elevated();
    let mut volumes = Vec::new();
    let mut seen_mounts: HashSet<String> = HashSet::new();

    // 1. Enumerate local volumes via FindFirstVolumeW/FindNextVolumeW to capture volume GUIDs
    //    and folder-mounted volumes in addition to drive letters.
    for (volume_guid, mount_points) in enumerate_local_volumes()? {
        if mount_points.is_empty() {
            // Unmounted partitions (e.g. EFI System / Recovery) have no user-accessible mount path.
            debug!(volume_guid = %volume_guid, "skipping unmounted volume");
            continue;
        }

        let primary_mount = mount_points[0].clone();
        for mp in &mount_points {
            seen_mounts.insert(normalize_mount_key(mp));
        }

        if let Some(info) = query_volume_info(&primary_mount, mount_points, Some(volume_guid), elevated) {
            volumes.push(info);
        }
    }

    // 2. Enumerate logical drive strings to catch mapped network drives (UNC/SMB) or virtual
    //    subst drives that FindFirstVolumeW does not report.
    for drive_root in enumerate_logical_drives()? {
        let key = normalize_mount_key(&drive_root);
        if seen_mounts.contains(&key) {
            continue;
        }
        seen_mounts.insert(key);

        if let Some(info) = query_volume_info(&drive_root, vec![drive_root.clone()], None, elevated) {
            volumes.push(info);
        }
    }

    volumes.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    Ok(volumes)
}

fn enumerate_local_volumes() -> Result<Vec<(String, Vec<PathBuf>)>> {
    let mut results = Vec::new();
    let mut buf = vec![0u16; 512];

    // SAFETY: `buf` is valid for `buf.len()` UTF-16 code units; handle is closed via `FindVolumeClose`.
    unsafe {
        let handle = FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32);
        if handle == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            return Err(DmapError::VolumeDiscovery(format!(
                "FindFirstVolumeW failed: {err}"
            )));
        }

        loop {
            let guid = utf16_nul_to_string(&buf);
            let mounts = get_volume_mount_points(&buf);
            results.push((guid, mounts));

            buf.fill(0);
            if FindNextVolumeW(handle, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                let last_err = GetLastError();
                if last_err != ERROR_NO_MORE_FILES {
                    debug!(error_code = last_err, "FindNextVolumeW stopped with error");
                }
                break;
            }
        }

        FindVolumeClose(handle);
    }

    Ok(results)
}

fn get_volume_mount_points(volume_guid_nul: &[u16]) -> Vec<PathBuf> {
    let mut cap: u32 = 512;
    loop {
        let mut buf = vec![0u16; cap as usize];
        let mut returned: u32 = 0;

        // SAFETY: `volume_guid_nul` is NUL-terminated UTF-16; `buf` holds `cap` u16 elements.
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume_guid_nul.as_ptr(),
                buf.as_mut_ptr(),
                cap,
                &mut returned,
            )
        };

        if ok != 0 {
            let len = (returned as usize).min(buf.len());
            return parse_multi_sz(&buf[..len]);
        }

        let err = unsafe { GetLastError() };
        if err == ERROR_MORE_DATA && returned > cap {
            cap = returned;
            continue;
        }

        return Vec::new();
    }
}

fn enumerate_logical_drives() -> Result<Vec<PathBuf>> {
    // SAFETY: Query required buffer length with null/0 first.
    let needed = unsafe { GetLogicalDriveStringsW(0, std::ptr::null_mut()) };
    if needed == 0 {
        let err = std::io::Error::last_os_error();
        return Err(DmapError::VolumeDiscovery(format!(
            "GetLogicalDriveStringsW failed: {err}"
        )));
    }

    let mut buf = vec![0u16; needed as usize + 1];
    // SAFETY: `buf` has length >= `needed`.
    let written = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
    if written == 0 {
        let err = std::io::Error::last_os_error();
        return Err(DmapError::VolumeDiscovery(format!(
            "GetLogicalDriveStringsW read failed: {err}"
        )));
    }

    Ok(parse_multi_sz(&buf[..written as usize]))
}

fn query_volume_info(
    mount_point: &Path,
    mount_points: Vec<PathBuf>,
    volume_id: Option<String>,
    elevated: bool,
) -> Option<VolumeInfo> {
    let root_wide = path_to_wide_nul(mount_point);

    // SAFETY: `root_wide` is NUL-terminated UTF-16.
    let drive_kind = match unsafe { GetDriveTypeW(root_wide.as_ptr()) } {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        DRIVE_CDROM => DriveKind::CdRom,
        DRIVE_RAMDISK => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    };

    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 261];
    let mut serial: u32 = 0;
    let mut max_comp_len: u32 = 0;
    let mut fs_flags: u32 = 0;

    // SAFETY: Buffers are stack-allocated with exact sizes passed to Win32.
    let vol_ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            label_buf.as_mut_ptr(),
            label_buf.len() as u32,
            &mut serial,
            &mut max_comp_len,
            &mut fs_flags,
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };

    if vol_ok == 0 {
        // Common for empty card readers, optical drives, or disconnected network shares.
        debug!(
            mount = %mount_point.display(),
            drive_kind = %drive_kind,
            error = %std::io::Error::last_os_error(),
            "volume not ready or inaccessible; skipping"
        );
        return None;
    }

    let label = utf16_nul_to_string(&label_buf);
    let fs_raw = utf16_nul_to_string(&fs_buf);
    let fs_type = if drive_kind == DriveKind::Network && fs_raw.is_empty() {
        FileSystemType::Smb
    } else {
        FileSystemType::parse(&fs_raw)
    };

    let mut available_bytes: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut free_bytes: u64 = 0;

    // SAFETY: Valid pointers to u64 output variables.
    unsafe {
        GetDiskFreeSpaceExW(
            root_wide.as_ptr(),
            &mut available_bytes,
            &mut total_bytes,
            &mut free_bytes,
        );
    }

    let mut sectors_per_cluster: u32 = 0;
    let mut bytes_per_sector: u32 = 0;
    let mut free_clusters: u32 = 0;
    let mut total_clusters: u32 = 0;

    // SAFETY: Valid pointers to u32 output variables.
    let cluster_ok = unsafe {
        GetDiskFreeSpaceW(
            root_wide.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut free_clusters,
            &mut total_clusters,
        )
    };
    let cluster_size = if cluster_ok != 0 {
        sectors_per_cluster.saturating_mul(bytes_per_sector)
    } else {
        0
    };

    let device_path = derive_device_path(mount_point, volume_id.as_deref(), drive_kind);

    let mft_eligibility = if !matches!(
        drive_kind,
        DriveKind::Fixed | DriveKind::Removable | DriveKind::RamDisk
    ) || device_path.is_none()
    {
        MftEligibility::NotLocalVolume
    } else if !fs_type.is_ntfs() {
        MftEligibility::UnsupportedFileSystem
    } else if elevated {
        MftEligibility::Eligible
    } else {
        MftEligibility::RequiresElevation
    };

    Some(VolumeInfo {
        mount_point: mount_point.to_path_buf(),
        mount_points,
        volume_id,
        device_path,
        label,
        fs_type,
        drive_kind,
        total_bytes,
        free_bytes,
        available_bytes,
        cluster_size,
        mft_eligibility,
    })
}

fn derive_device_path(
    mount_point: &Path,
    volume_id: Option<&str>,
    drive_kind: DriveKind,
) -> Option<String> {
    if matches!(drive_kind, DriveKind::Network | DriveKind::CdRom) {
        return None;
    }

    let s = mount_point.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive_letter = (bytes[0] as char).to_ascii_uppercase();
        return Some(format!(r"\\.\{drive_letter}:"));
    }

    volume_id.map(|guid| guid.trim_end_matches('\\').to_string())
}

fn path_to_wide_nul(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !wide.ends_with(&[0]) {
        wide.push(0);
    }
    wide
}

fn utf16_nul_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

fn parse_multi_sz(buf: &[u16]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < buf.len() {
        let rel_end = buf[start..]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(buf.len() - start);
        if rel_end == 0 {
            break;
        }
        let s = OsString::from_wide(&buf[start..start + rel_end]);
        out.push(PathBuf::from(s));
        start += rel_end + 1;
    }
    out
}

fn normalize_mount_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_uppercase()
}
