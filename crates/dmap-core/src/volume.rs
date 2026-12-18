use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Known filesystem types detected during volume discovery.
///
/// Names are normalized from both Windows (`GetVolumeInformationW`: `NTFS`, `FAT32`, `exFAT`,
/// `FAT`, `ReFS`, `UDF`, `CDFS`, ...) and Linux (`/proc/self/mountinfo`: `ntfs3`, `vfat`,
/// `exfat`, `ext4`, `btrfs`, `fuse.ntfs-3g`, `cifs`, `nfs4`, ...) spellings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileSystemType {
    Ntfs,
    ReFs,
    Fat32,
    ExFat,
    /// FAT12/FAT16, or a FAT volume whose exact variant is unknown (e.g. Linux `vfat`).
    Fat,
    Smb,
    Ext4,
    Apfs,
    Btrfs,
    Xfs,
    Zfs,
    Tmpfs,
    Ext2,
    Ext3,
    F2fs,
    Udf,
    Iso9660,
    Nfs,
    HfsPlus,
    Other(String),
}

impl FileSystemType {
    /// Parses a filesystem name string (case-insensitive) into [`FileSystemType`].
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        // FUSE drivers report `fuse.<driver>` (e.g. `fuse.ntfs-3g`, `fuse.exfat`).
        let name = lower.strip_prefix("fuse.").unwrap_or(&lower);
        match name {
            "ntfs" | "ntfs3" | "ntfs-3g" | "ntfs3g" | "lowntfs-3g" => Self::Ntfs,
            "refs" => Self::ReFs,
            "fat32" => Self::Fat32,
            "exfat" | "exfat-fuse" => Self::ExFat,
            "fat" | "fat12" | "fat16" | "vfat" | "msdos" | "umsdos" => Self::Fat,
            "smb" | "smb2" | "smb3" | "cifs" | "smbfs" => Self::Smb,
            "ext4" | "ext4dev" => Self::Ext4,
            "ext3" => Self::Ext3,
            "ext2" => Self::Ext2,
            "apfs" => Self::Apfs,
            "btrfs" => Self::Btrfs,
            "xfs" => Self::Xfs,
            "zfs" => Self::Zfs,
            "tmpfs" | "ramfs" => Self::Tmpfs,
            "f2fs" => Self::F2fs,
            "udf" => Self::Udf,
            "iso9660" | "cdfs" => Self::Iso9660,
            "nfs" | "nfs4" => Self::Nfs,
            "hfs" | "hfsplus" | "hfs+" => Self::HfsPlus,
            _ => Self::Other(trimmed.to_string()),
        }
    }

    #[inline]
    pub const fn is_ntfs(&self) -> bool {
        matches!(self, Self::Ntfs)
    }

    /// Returns `true` for the FAT family (FAT12/16/32 and exFAT).
    #[inline]
    pub const fn is_fat_family(&self) -> bool {
        matches!(self, Self::Fat | Self::Fat32 | Self::ExFat)
    }

    /// Returns `false` for filesystems that cannot contain hard links (FAT family, ISO 9660),
    /// letting scanners skip per-file link-count queries on them.
    #[inline]
    pub const fn supports_hard_links(&self) -> bool {
        !matches!(
            self,
            Self::Fat | Self::Fat32 | Self::ExFat | Self::Iso9660
        )
    }

    /// Returns `true` for network filesystems (SMB/CIFS, NFS).
    #[inline]
    pub const fn is_network(&self) -> bool {
        matches!(self, Self::Smb | Self::Nfs)
    }
}

impl fmt::Display for FileSystemType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ntfs => f.write_str("NTFS"),
            Self::ReFs => f.write_str("ReFS"),
            Self::Fat32 => f.write_str("FAT32"),
            Self::ExFat => f.write_str("exFAT"),
            Self::Fat => f.write_str("FAT"),
            Self::Smb => f.write_str("SMB"),
            Self::Ext4 => f.write_str("ext4"),
            Self::Apfs => f.write_str("APFS"),
            Self::Btrfs => f.write_str("Btrfs"),
            Self::Xfs => f.write_str("XFS"),
            Self::Zfs => f.write_str("ZFS"),
            Self::Tmpfs => f.write_str("tmpfs"),
            Self::Ext2 => f.write_str("ext2"),
            Self::Ext3 => f.write_str("ext3"),
            Self::F2fs => f.write_str("F2FS"),
            Self::Udf => f.write_str("UDF"),
            Self::Iso9660 => f.write_str("ISO 9660"),
            Self::Nfs => f.write_str("NFS"),
            Self::HfsPlus => f.write_str("HFS+"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

/// Physical or logical drive classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    CdRom,
    RamDisk,
    Unknown,
}

impl fmt::Display for DriveKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed => f.write_str("Fixed"),
            Self::Removable => f.write_str("Removable"),
            Self::Network => f.write_str("Network"),
            Self::CdRom => f.write_str("CD-ROM"),
            Self::RamDisk => f.write_str("RAM Disk"),
            Self::Unknown => f.write_str("Unknown"),
        }
    }
}

/// Whether raw NTFS `$MFT` reading can be used for a discovered volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MftEligibility {
    /// Volume is local NTFS and current process has elevation to read `$MFT`.
    Eligible,
    /// Volume is local NTFS, but administrator elevation is required for raw `$MFT` access.
    RequiresElevation,
    /// Filesystem is not NTFS.
    UnsupportedFileSystem,
    /// Volume is not a local block device (e.g. network share or optical media).
    NotLocalVolume,
    /// Raw NTFS `$MFT` reader is only supported on Windows.
    UnsupportedPlatform,
}

impl fmt::Display for MftEligibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eligible => f.write_str("Eligible (Admin)"),
            Self::RequiresElevation => f.write_str("Requires Admin"),
            Self::UnsupportedFileSystem => f.write_str("Non-NTFS"),
            Self::NotLocalVolume => f.write_str("Not Local"),
            Self::UnsupportedPlatform => f.write_str("Unsupported OS"),
        }
    }
}

/// Metadata describing a mounted drive, partition, or volume discovered on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    /// Primary mount path (e.g. `C:\`, `/`, `/mnt/data`).
    pub mount_point: PathBuf,
    /// All mount points associated with this volume (e.g. drive letter + mounted folders).
    pub mount_points: Vec<PathBuf>,
    /// OS volume GUID or device identifier (e.g. `\\?\Volume{...}\` or `/dev/nvme0n1p2`).
    pub volume_id: Option<String>,
    /// Raw device path for low-level volume open (e.g. `\\.\C:` or `\\?\Volume{...}`).
    pub device_path: Option<String>,
    /// Human-readable volume label (e.g. `OS`, `Data`).
    pub label: String,
    /// Detected filesystem type.
    pub fs_type: FileSystemType,
    /// Drive class (fixed, removable, network, etc.).
    pub drive_kind: DriveKind,
    /// Total capacity of the volume in bytes.
    pub total_bytes: u64,
    /// Free bytes on the volume (total free).
    pub free_bytes: u64,
    /// Bytes available to the current user (accounting for quotas).
    pub available_bytes: u64,
    /// Allocation unit (cluster / block) size in bytes (0 if unknown).
    pub cluster_size: u32,
    /// Raw NTFS `$MFT` scan eligibility.
    pub mft_eligibility: MftEligibility,
}

impl VolumeInfo {
    /// Used bytes on the volume (`total_bytes - free_bytes`).
    #[inline]
    pub const fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    /// Returns `true` if raw `$MFT` scanning is currently available without elevation.
    #[inline]
    pub const fn can_use_mft_now(&self) -> bool {
        matches!(self.mft_eligibility, MftEligibility::Eligible)
    }

    /// Returns `true` if the volume supports `$MFT` scanning (either now or after elevation).
    #[inline]
    pub const fn supports_mft(&self) -> bool {
        matches!(
            self.mft_eligibility,
            MftEligibility::Eligible | MftEligibility::RequiresElevation
        )
    }
}

#[cfg(test)]
mod tests {
    use super::FileSystemType;

    #[test]
    fn parses_windows_filesystem_names() {
        assert_eq!(FileSystemType::parse("NTFS"), FileSystemType::Ntfs);
        assert_eq!(FileSystemType::parse("FAT32"), FileSystemType::Fat32);
        assert_eq!(FileSystemType::parse("exFAT"), FileSystemType::ExFat);
        assert_eq!(FileSystemType::parse("FAT"), FileSystemType::Fat);
        assert_eq!(FileSystemType::parse("ReFS"), FileSystemType::ReFs);
        assert_eq!(FileSystemType::parse("UDF"), FileSystemType::Udf);
        assert_eq!(FileSystemType::parse("CDFS"), FileSystemType::Iso9660);
    }

    #[test]
    fn parses_linux_filesystem_names() {
        assert_eq!(FileSystemType::parse("ntfs3"), FileSystemType::Ntfs);
        assert_eq!(FileSystemType::parse("fuse.ntfs-3g"), FileSystemType::Ntfs);
        assert_eq!(FileSystemType::parse("vfat"), FileSystemType::Fat);
        assert_eq!(FileSystemType::parse("exfat"), FileSystemType::ExFat);
        assert_eq!(FileSystemType::parse("fuse.exfat"), FileSystemType::ExFat);
        assert_eq!(FileSystemType::parse("ext3"), FileSystemType::Ext3);
        assert_eq!(FileSystemType::parse("cifs"), FileSystemType::Smb);
        assert_eq!(FileSystemType::parse("nfs4"), FileSystemType::Nfs);
        assert_eq!(
            FileSystemType::parse("fuse.sshfs"),
            FileSystemType::Other("fuse.sshfs".into())
        );
    }

    #[test]
    fn fat_family_has_no_hard_links() {
        assert!(!FileSystemType::Fat32.supports_hard_links());
        assert!(!FileSystemType::ExFat.supports_hard_links());
        assert!(!FileSystemType::Fat.supports_hard_links());
        assert!(FileSystemType::Ntfs.supports_hard_links());
        assert!(FileSystemType::Ext4.supports_hard_links());
    }
}
