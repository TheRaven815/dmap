use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Known filesystem types detected during volume discovery.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileSystemType {
    Ntfs,
    ReFs,
    Fat32,
    ExFat,
    Fat,
    Smb,
    Ext4,
    Apfs,
    Btrfs,
    Xfs,
    Zfs,
    Tmpfs,
    Other(String),
}

impl FileSystemType {
    /// Parses a filesystem name string (case-insensitive) into [`FileSystemType`].
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("ntfs") {
            Self::Ntfs
        } else if trimmed.eq_ignore_ascii_case("refs") {
            Self::ReFs
        } else if trimmed.eq_ignore_ascii_case("fat32") {
            Self::Fat32
        } else if trimmed.eq_ignore_ascii_case("exfat") {
            Self::ExFat
        } else if trimmed.eq_ignore_ascii_case("fat") || trimmed.eq_ignore_ascii_case("fat16") {
            Self::Fat
        } else if trimmed.eq_ignore_ascii_case("smb")
            || trimmed.eq_ignore_ascii_case("cifs")
            || trimmed.eq_ignore_ascii_case("smbfs")
        {
            Self::Smb
        } else if trimmed.eq_ignore_ascii_case("ext4") {
            Self::Ext4
        } else if trimmed.eq_ignore_ascii_case("apfs") {
            Self::Apfs
        } else if trimmed.eq_ignore_ascii_case("btrfs") {
            Self::Btrfs
        } else if trimmed.eq_ignore_ascii_case("xfs") {
            Self::Xfs
        } else if trimmed.eq_ignore_ascii_case("zfs") {
            Self::Zfs
        } else if trimmed.eq_ignore_ascii_case("tmpfs") {
            Self::Tmpfs
        } else {
            Self::Other(trimmed.to_string())
        }
    }

    #[inline]
    pub const fn is_ntfs(&self) -> bool {
        matches!(self, Self::Ntfs)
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
