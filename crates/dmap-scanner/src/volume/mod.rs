//! Cross-platform drive, mount point, and volume discovery.

use std::path::Path;

use dmap_core::{Result, VolumeInfo};

#[cfg(windows)]
mod windows;

#[cfg(unix)]
mod unix;

#[cfg(target_os = "linux")]
pub(crate) use unix::linux::{is_pseudo_fs, read_mount_table};

/// Returns `true` if the current process has elevated/administrator privileges.
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        windows::is_elevated()
    }
    #[cfg(unix)]
    {
        unix::is_elevated()
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Enumerates mounted drives and volumes along with filesystem type, capacity, cluster size,
/// and NTFS `$MFT` scan eligibility.
pub fn discover_volumes() -> Result<Vec<VolumeInfo>> {
    #[cfg(windows)]
    {
        windows::discover_volumes()
    }
    #[cfg(unix)]
    {
        unix::discover_volumes()
    }
    #[cfg(not(any(windows, unix)))]
    {
        Ok(Vec::new())
    }
}

/// Finds the most specific discovered volume containing `path` (longest mount-point prefix match).
pub fn volume_for_path(path: &Path) -> Result<Option<VolumeInfo>> {
    let volumes = discover_volumes()?;
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let target_norm = normalize_path_for_match(&canonical);

    let mut best: Option<(usize, VolumeInfo)> = None;
    for vol in volumes {
        for mp in &vol.mount_points {
            let mp_norm = normalize_path_for_match(mp);
            if path_starts_with_mount(&target_norm, &mp_norm) {
                let score = mp_norm.len();
                if best.as_ref().is_none_or(|(best_len, _)| score > *best_len) {
                    best = Some((score, vol.clone()));
                }
            }
        }
    }

    Ok(best.map(|(_, vol)| vol))
}

fn normalize_path_for_match(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
        stripped.replace('/', "\\").to_ascii_uppercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

fn path_starts_with_mount(target: &str, mount: &str) -> bool {
    if mount.is_empty() {
        return false;
    }
    if target == mount {
        return true;
    }
    if mount.ends_with(['\\', '/']) {
        target.starts_with(mount)
    } else if let Some(rest) = target.strip_prefix(mount) {
        rest.starts_with(['\\', '/'])
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_at_least_one_volume_on_host() {
        let volumes = discover_volumes().expect("volume discovery should succeed");
        assert!(
            !volumes.is_empty(),
            "host system should report at least one mounted volume"
        );
        for vol in &volumes {
            assert!(!vol.mount_point.as_os_str().is_empty());
            assert!(!vol.mount_points.is_empty());
        }
    }

    #[test]
    fn resolves_volume_for_current_dir() {
        let cwd = std::env::current_dir().expect("cwd should exist");
        let vol = volume_for_path(&cwd)
            .expect("volume_for_path should succeed")
            .expect("cwd should belong to a discovered volume");
        assert!(vol.total_bytes > 0);
        assert!(vol.cluster_size > 0);
    }
}
