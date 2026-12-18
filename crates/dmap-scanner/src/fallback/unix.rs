//! Unix (Linux/macOS) parallel directory enumerator using `read_dir` + `DirEntry::metadata` (lstat)
//! (`st_blocks * 512` allocated size, symlink loop protection, and `(st_dev, st_ino)` hard-link keys).

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use dmap_core::NodeFlags;

use crate::fallback::{DirEntryInfo, ReadDirError};

pub(crate) fn read_directory_entries(
    dir_path: &Path,
    _cluster_size: u64,
    deduplicate_hard_links: bool,
) -> std::result::Result<Vec<DirEntryInfo>, ReadDirError> {
    let rd = std::fs::read_dir(dir_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            ReadDirError::AccessDenied(err.to_string())
        } else {
            ReadDirError::Other(err.to_string())
        }
    })?;

    let mut entries = Vec::with_capacity(32);

    for item in rd {
        let Ok(entry) = item else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();

        // `DirEntry::metadata` is an `fstatat(dirfd, name, AT_SYMLINK_NOFOLLOW)`: symlinks are
        // never followed and no full path has to be resolved per entry.
        let Ok(meta) = entry.metadata() else {
            continue;
        };

        let ft = meta.file_type();
        let is_symlink = ft.is_symlink();
        let is_dir = ft.is_dir();

        let mut flags = NodeFlags::empty();
        if is_dir {
            flags |= NodeFlags::DIRECTORY;
        }
        if is_symlink {
            flags |= NodeFlags::REPARSE_POINT;
        }
        if name.starts_with('.') {
            flags |= NodeFlags::HIDDEN;
        }

        let mtime = meta.mtime();

        if is_dir && !is_symlink {
            entries.push(DirEntryInfo {
                name,
                full_path: Some(entry.path()),
                logical_size: 0,
                allocated_size: 0,
                mtime,
                flags,
                hard_link_key: None,
            });
            continue;
        }

        // A symlink's `st_size` is the length of its target path, not data: count it as 0 like
        // Windows junctions/symlinks (its real disk usage, if any, stays in `st_blocks`).
        let logical_size = if is_symlink { 0 } else { meta.len() };
        let allocated_size = meta.blocks().saturating_mul(512);
        if allocated_size < logical_size && logical_size > 0 && !is_symlink {
            flags |= NodeFlags::SPARSE;
        }

        let hard_link_key = if deduplicate_hard_links && !is_symlink && meta.nlink() > 1 {
            Some((meta.dev(), meta.ino()))
        } else {
            None
        };

        entries.push(DirEntryInfo {
            name,
            full_path: None,
            logical_size,
            allocated_size,
            mtime,
            flags,
            hard_link_key,
        });
    }

    Ok(entries)
}
