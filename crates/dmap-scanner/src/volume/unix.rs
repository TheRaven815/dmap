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
    #[cfg(target_os = "linux")]
    let mut volumes = linux::discover();

    #[cfg(not(target_os = "linux"))]
    let mut volumes = {
        let mut v = Vec::new();
        let root = PathBuf::from("/");
        if let Some(info) = stat_mount(root, "/", "unknown") {
            v.push(info);
        }
        v
    };

    volumes.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    Ok(volumes)
}

/// Queries capacity and block size for `mount_point` with `statvfs` and builds a [`VolumeInfo`]
/// with default classification (refined by the Linux discovery code).
fn stat_mount(mount_point: PathBuf, device: &str, fs_raw: &str) -> Option<VolumeInfo> {
    let c_path = CString::new(mount_point.as_os_str().as_bytes()).ok()?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `vfs` is valid writable storage.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
    if rc != 0 {
        return None;
    }

    #[allow(clippy::unnecessary_cast)]
    let (frsize, blocks, bfree, bavail) = (
        if vfs.f_frsize > 0 {
            vfs.f_frsize as u64
        } else {
            vfs.f_bsize as u64
        },
        vfs.f_blocks as u64,
        vfs.f_bfree as u64,
        vfs.f_bavail as u64,
    );
    let total_bytes = blocks.saturating_mul(frsize);
    let free_bytes = bfree.saturating_mul(frsize);
    let available_bytes = bavail.saturating_mul(frsize);
    let cluster_size = frsize.min(u32::MAX as u64) as u32;

    let fs_type = FileSystemType::parse(fs_raw);
    let drive_kind = if fs_type.is_network() {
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
pub(crate) mod linux {
    use std::collections::HashMap;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use dmap_core::{DriveKind, FileSystemType, VolumeInfo};

    use super::stat_mount;

    /// One parsed line of `/proc/self/mountinfo` (or `/proc/mounts`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct MountEntry {
        /// `major:minor` reported by the kernel for the mounted superblock.
        pub dev: String,
        /// Root of the mount within its filesystem (`/` unless bind-mounted or a btrfs subvolume).
        pub root: String,
        pub mount_point: PathBuf,
        pub fs_type: String,
        pub source: String,
    }

    pub(crate) fn discover() -> Vec<VolumeInfo> {
        let entries = read_mount_table();
        let mut volumes: Vec<VolumeInfo> = Vec::new();
        // (device, fs root) -> index in `volumes`; groups bind mounts of the same filesystem root.
        let mut groups: HashMap<(String, String), usize> = HashMap::new();
        let mut label_cache = LabelCache::default();

        for entry in entries {
            if !is_user_visible_mount(&entry) {
                continue;
            }
            // Single files bind-mounted over a path (e.g. container/WSL config files) are not
            // volumes a user can browse.
            if !entry.mount_point.is_dir() {
                continue;
            }

            let key = (entry.dev.clone(), entry.root.clone());
            if let Some(&idx) = groups.get(&key) {
                let vol = &mut volumes[idx];
                vol.mount_points.push(entry.mount_point.clone());
                // Prefer the shortest path as the primary mount point.
                if entry.mount_point.as_os_str().len() < vol.mount_point.as_os_str().len() {
                    vol.mount_point = entry.mount_point.clone();
                }
                continue;
            }

            let Some(mut info) = stat_mount(entry.mount_point.clone(), &entry.source, &entry.fs_type)
            else {
                continue;
            };

            let block_dev = block_device_numbers(&entry);
            let udev = block_dev.and_then(read_udev_properties).unwrap_or_default();

            // `fuseblk` (ntfs-3g, exfat-fuse) hides the real filesystem; udev knows it.
            if let Some(real_fs) = udev.get("ID_FS_TYPE")
                && (matches!(info.fs_type, FileSystemType::Other(_))
                    || matches!(info.fs_type, FileSystemType::Fat))
            {
                let parsed = FileSystemType::parse(real_fs);
                if !matches!(parsed, FileSystemType::Other(_)) {
                    info.fs_type = parsed;
                }
            }
            if matches!(info.fs_type, FileSystemType::Fat)
                && udev
                    .get("ID_FS_VERSION")
                    .is_some_and(|v| v.eq_ignore_ascii_case("FAT32"))
            {
                info.fs_type = FileSystemType::Fat32;
            }

            info.label = udev
                .get("ID_FS_LABEL")
                .filter(|l| !l.is_empty())
                .map(|l| unescape_udev(l))
                .or_else(|| label_cache.label_for(&entry.source))
                .unwrap_or_default();

            info.drive_kind = classify_drive(&entry, &info.fs_type, block_dev);

            groups.insert(key, volumes.len());
            volumes.push(info);
        }

        volumes
    }

    /// Reads `/proc/self/mountinfo` (falling back to `/proc/mounts`), dropping mounts that are
    /// fully hidden by a later mount on the same path.
    pub(crate) fn read_mount_table() -> Vec<MountEntry> {
        let mut entries: Vec<MountEntry> =
            if let Ok(contents) = std::fs::read_to_string("/proc/self/mountinfo") {
                contents.lines().filter_map(parse_mountinfo_line).collect()
            } else if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
                contents.lines().filter_map(parse_proc_mounts_line).collect()
            } else {
                Vec::new()
            };

        // A later mount on the same mount point shadows the earlier one.
        let mut last_index: HashMap<PathBuf, usize> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            last_index.insert(e.mount_point.clone(), i);
        }
        let mut i = 0usize;
        entries.retain(|e| {
            let keep = last_index.get(&e.mount_point) == Some(&i);
            i += 1;
            keep
        });
        entries
    }

    /// Parses `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue`.
    pub(crate) fn parse_mountinfo_line(line: &str) -> Option<MountEntry> {
        let (pre, post) = line.split_once(" - ")?;
        let mut pre_fields = pre.split(' ');
        let _mount_id = pre_fields.next()?;
        let _parent_id = pre_fields.next()?;
        let dev = pre_fields.next()?.to_string();
        let root = unescape_octal(pre_fields.next()?);
        let mount_point = PathBuf::from(unescape_octal(pre_fields.next()?));

        let mut post_fields = post.split(' ');
        let fs_type = unescape_octal(post_fields.next()?);
        let source = unescape_octal(post_fields.next().unwrap_or(""));

        Some(MountEntry {
            dev,
            root,
            mount_point,
            fs_type,
            source,
        })
    }

    fn parse_proc_mounts_line(line: &str) -> Option<MountEntry> {
        let mut parts = line.split_whitespace();
        let source = unescape_octal(parts.next()?);
        let mount_point = PathBuf::from(unescape_octal(parts.next()?));
        let fs_type = unescape_octal(parts.next()?);
        Some(MountEntry {
            dev: source.clone(),
            root: "/".to_string(),
            mount_point,
            fs_type,
            source,
        })
    }

    /// Decodes the kernel's `\ooo` octal escapes (space, tab, newline, backslash) in mount paths.
    pub(crate) fn unescape_octal(raw: &str) -> String {
        if !raw.contains('\\') {
            return raw.to_string();
        }
        let bytes = raw.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\'
                && i + 3 < bytes.len()
                && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
            {
                let val = (bytes[i + 1] - b'0') as u32 * 64
                    + (bytes[i + 2] - b'0') as u32 * 8
                    + (bytes[i + 3] - b'0') as u32;
                out.push(val.min(255) as u8);
                i += 4;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Decodes udev's `\xNN` escapes (used in labels and `/dev/disk/by-label` names).
    pub(crate) fn unescape_udev(raw: &str) -> String {
        if !raw.contains("\\x") {
            return raw.to_string();
        }
        let bytes = raw.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\'
                && bytes.get(i + 1) == Some(&b'x')
                && let Some(hex) = raw.get(i + 2..i + 4)
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 4;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Virtual/kernel filesystems that never hold user data.
    pub(crate) fn is_pseudo_fs(fs: &str) -> bool {
        matches!(
            fs,
            "proc"
                | "sysfs"
                | "devtmpfs"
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
                | "bpf"
                | "nsfs"
                | "rpc_pipefs"
                | "selinuxfs"
                | "nfsd"
                | "rootfs"
                | "squashfs"
                | "fuse.gvfsd-fuse"
                | "fuse.portal"
                | "fuse.snapfuse"
                | "fuse.lxcfs"
                | "fuse.xdg-document-portal"
        )
    }

    /// Hides kernel pseudo filesystems, system tmpfs/overlay mounts and snap images while keeping
    /// real disks, USB media (`/run/media`, `/media`), network shares and WSL drive mounts.
    pub(crate) fn is_user_visible_mount(entry: &MountEntry) -> bool {
        let mp = entry.mount_point.as_path();
        if mp == Path::new("/") {
            return true;
        }
        if is_pseudo_fs(&entry.fs_type) {
            return false;
        }
        for sys_prefix in ["/proc", "/sys", "/dev"] {
            if mp.starts_with(sys_prefix) {
                return false;
            }
        }
        // Snap images, container layers and WSL plumbing (`/mnt/wslg`, `/usr/lib/wsl`, the
        // WSL kernel-headers image); the Windows drives under `/mnt/<letter>` stay visible.
        for infra_prefix in [
            "/snap",
            "/var/lib/docker",
            "/var/lib/containers",
            "/mnt/wsl",
            "/mnt/wslg",
            "/usr/lib/wsl",
            "/usr/lib/modules",
        ] {
            if mp.starts_with(infra_prefix) {
                return false;
            }
        }
        if mp.to_string_lossy().contains("-microsoft-standard") {
            return false;
        }
        let is_mem_fs = matches!(entry.fs_type.as_str(), "tmpfs" | "ramfs" | "overlay");
        let in_system_area = mp.starts_with("/run") || mp.starts_with("/usr");
        // Hidden runtime dirs such as `/tmp/.X11-unix` or `/tmp/.ICE-unix`.
        let is_hidden_dir = mp
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        !(is_mem_fs && (in_system_area || is_hidden_dir))
    }

    /// Returns `(major, minor)` of the backing block device, if any.
    fn block_device_numbers(entry: &MountEntry) -> Option<(u32, u32)> {
        if entry.source.starts_with("/dev/")
            && let Ok(meta) = std::fs::metadata(&entry.source)
        {
            let rdev = meta.rdev();
            if rdev != 0 {
                return Some(split_dev(rdev));
            }
        }
        let (maj, min) = entry.dev.split_once(':')?;
        let maj: u32 = maj.parse().ok()?;
        let min: u32 = min.parse().ok()?;
        // Major 0 = anonymous device (tmpfs, btrfs subvolume, network FS): no block device.
        (maj != 0).then_some((maj, min))
    }

    /// glibc `dev_t` encoding (`gnu_dev_major` / `gnu_dev_minor`).
    pub(crate) fn split_dev(dev: u64) -> (u32, u32) {
        let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff);
        let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff);
        (major as u32, minor as u32)
    }

    /// Reads `E:KEY=VALUE` properties from the udev database (world-readable, no root needed).
    fn read_udev_properties((maj, min): (u32, u32)) -> Option<HashMap<String, String>> {
        let contents = std::fs::read_to_string(format!("/run/udev/data/b{maj}:{min}")).ok()?;
        Some(
            contents
                .lines()
                .filter_map(|l| l.strip_prefix("E:"))
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn classify_drive(
        entry: &MountEntry,
        fs_type: &FileSystemType,
        block_dev: Option<(u32, u32)>,
    ) -> DriveKind {
        let fs = entry.fs_type.as_str();
        if fs_type.is_network()
            || matches!(
                fs,
                "9p" | "virtiofs"
                    | "drvfs"
                    | "ceph"
                    | "glusterfs"
                    | "afs"
                    | "davfs"
                    | "fuse.sshfs"
                    | "fuse.rclone"
                    | "fuse.davfs2"
            )
        {
            return DriveKind::Network;
        }
        if matches!(fs_type, FileSystemType::Iso9660) {
            return DriveKind::CdRom;
        }
        if matches!(fs_type, FileSystemType::Tmpfs) {
            return DriveKind::RamDisk;
        }
        let dev_name = entry.source.rsplit('/').next().unwrap_or("");
        if dev_name.starts_with("sr") {
            return DriveKind::CdRom;
        }
        if dev_name.starts_with("zram") {
            return DriveKind::RamDisk;
        }
        if let Some((maj, min)) = block_dev
            && let Ok(sys_path) = std::fs::canonicalize(format!("/sys/dev/block/{maj}:{min}"))
        {
            let sys_str = sys_path.to_string_lossy();
            // USB sticks and external USB disks (many of which report `removable=0`).
            if sys_str.contains("/usb") || sys_str.contains("/mmc_host/") {
                return DriveKind::Removable;
            }
            for candidate in [sys_path.join("removable"), sys_path.join("../removable")] {
                if std::fs::read_to_string(candidate).is_ok_and(|s| s.trim() == "1") {
                    return DriveKind::Removable;
                }
            }
        }
        DriveKind::Fixed
    }

    /// Lazily built map of canonical device path -> label from `/dev/disk/by-label`.
    #[derive(Default)]
    struct LabelCache {
        map: Option<HashMap<PathBuf, String>>,
    }

    impl LabelCache {
        fn label_for(&mut self, source: &str) -> Option<String> {
            if !source.starts_with("/dev/") {
                return None;
            }
            let map = self.map.get_or_insert_with(|| {
                let mut m = HashMap::new();
                if let Ok(rd) = std::fs::read_dir("/dev/disk/by-label") {
                    for entry in rd.flatten() {
                        if let Ok(target) = std::fs::canonicalize(entry.path()) {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            m.insert(target, unescape_udev(&name));
                        }
                    }
                }
                m
            });
            let canonical = std::fs::canonicalize(source).ok()?;
            map.get(&canonical).cloned()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_mountinfo_lines() {
            let e = parse_mountinfo_line(
                "36 35 98:0 /mnt1 /mnt/my\\040disk rw,noatime master:1 - ext3 /dev/root rw",
            )
            .unwrap();
            assert_eq!(e.dev, "98:0");
            assert_eq!(e.root, "/mnt1");
            assert_eq!(e.mount_point, PathBuf::from("/mnt/my disk"));
            assert_eq!(e.fs_type, "ext3");
            assert_eq!(e.source, "/dev/root");

            let fuse = parse_mountinfo_line(
                "90 30 8:17 / /media/usb rw,relatime shared:50 - fuseblk /dev/sdb1 rw,user_id=0",
            )
            .unwrap();
            assert_eq!(fuse.fs_type, "fuseblk");
            assert_eq!(fuse.mount_point, PathBuf::from("/media/usb"));
        }

        #[test]
        fn unescapes_kernel_and_udev_escapes() {
            assert_eq!(unescape_octal(r"/a\040b\011c\134d"), "/a b\tc\\d");
            assert_eq!(unescape_octal("/plain"), "/plain");
            assert_eq!(unescape_udev(r"My\x20USB"), "My USB");
        }

        #[test]
        fn filters_system_mounts() {
            let mk = |mp: &str, fs: &str| MountEntry {
                dev: "0:1".into(),
                root: "/".into(),
                mount_point: PathBuf::from(mp),
                fs_type: fs.into(),
                source: "none".into(),
            };
            assert!(is_user_visible_mount(&mk("/", "ext4")));
            assert!(is_user_visible_mount(&mk("/boot/efi", "vfat")));
            assert!(is_user_visible_mount(&mk("/run/media/u/USB", "exfat")));
            assert!(is_user_visible_mount(&mk("/mnt/c", "9p")));
            assert!(is_user_visible_mount(&mk("/tmp", "tmpfs")));
            assert!(!is_user_visible_mount(&mk("/proc", "proc")));
            assert!(!is_user_visible_mount(&mk("/sys/fs/cgroup", "cgroup2")));
            assert!(!is_user_visible_mount(&mk("/run/user/1000", "tmpfs")));
            assert!(!is_user_visible_mount(&mk("/snap/core/1", "squashfs")));
            assert!(!is_user_visible_mount(&mk("/tmp/.X11-unix", "tmpfs")));
            assert!(!is_user_visible_mount(&mk("/mnt/wslg", "tmpfs")));
            assert!(!is_user_visible_mount(&mk("/usr/lib/wsl/drivers", "9p")));
            assert!(is_user_visible_mount(&mk("/mnt/d", "9p")));
            assert!(is_user_visible_mount(&mk("/home", "btrfs")));
        }

        #[test]
        fn splits_glibc_dev_numbers() {
            // makedev(8, 17)
            assert_eq!(split_dev((8 << 8) | 17), (8, 17));
            // makedev(259, 3) (NVMe)
            let dev = ((259u64 & 0xfff) << 8) | (3 & 0xff);
            assert_eq!(split_dev(dev), (259, 3));
        }
    }
}
