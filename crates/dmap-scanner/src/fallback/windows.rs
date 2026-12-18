//! Windows high-speed directory enumerator (`FindFirstFileExW` with `FindExInfoBasic`
//! and `FIND_FIRST_EX_LARGE_FETCH`, cluster-aligned / compressed / sparse allocated size,
//! reparse/cloud detection, and hard-link file-index lookup).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use dmap_core::NodeFlags;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
    FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    GetCompressedFileSizeW, GetFileInformationByHandle, GetFullPathNameW, INVALID_FILE_SIZE,
    OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};

use crate::fallback::{DirEntryInfo, ReadDirError};
use crate::mft::parser::{IO_REPARSE_TAG_WOF, filetime_to_unix_secs, is_cloud_reparse_tag};

struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: Valid find handle closed once on drop.
            unsafe {
                FindClose(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: Valid file/device handle closed once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Checks whether the storage device backing `device_path` (e.g. `\\.\C:`) reports a rotational
/// seek penalty (spinning HDD). Returns `None` if the query is unsupported or requires elevation.
pub(crate) fn detect_seek_penalty(device_path: &str) -> Option<bool> {
    let mut wide: Vec<u16> = std::ffi::OsStr::new(device_path).encode_wide().collect();
    wide.push(0);

    // SAFETY: Standard Win32 metadata-only open (`dwDesiredAccess = 0`).
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let handle = OwnedHandle(handle);

    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut returned: u32 = 0;

    // SAFETY: Valid input/output structs passed to DeviceIoControl.
    let ok = unsafe {
        DeviceIoControl(
            handle.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&mut desc as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast(),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };

    if ok != 0 && returned as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        Some(desc.IncursSeekPenalty != 0)
    } else {
        None
    }
}

/// Enumerates immediate children of `dir_path` using `FindFirstFileExW` (`FindExInfoBasic` +
/// `FIND_FIRST_EX_LARGE_FETCH`).
pub(crate) fn read_directory_entries(
    dir_path: &Path,
    cluster_size: u64,
    deduplicate_hard_links: bool,
) -> std::result::Result<Vec<DirEntryInfo>, ReadDirError> {
    let pattern = make_extended_search_pattern(dir_path);
    let mut find_data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };

    // SAFETY: `pattern` is NUL-terminated UTF-16; `find_data` is valid output storage.
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&mut find_data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let code = unsafe { GetLastError() };
        let err = std::io::Error::from_raw_os_error(code as i32);
        if code == ERROR_ACCESS_DENIED {
            return Err(ReadDirError::AccessDenied(err.to_string()));
        }
        if code == ERROR_NO_MORE_FILES {
            return Ok(Vec::new());
        }
        return Err(ReadDirError::Other(err.to_string()));
    }

    let handle = FindHandle(handle);
    let mut entries = Vec::with_capacity(32);

    loop {
        if let Some(entry) = parse_find_data(
            dir_path,
            &find_data,
            cluster_size,
            deduplicate_hard_links,
        ) {
            entries.push(entry);
        }

        // SAFETY: Valid active search handle and `find_data` buffer.
        let has_next = unsafe { FindNextFileW(handle.0, &mut find_data) };
        if has_next == 0 {
            break;
        }
    }

    Ok(entries)
}

fn parse_find_data(
    parent_dir: &Path,
    data: &WIN32_FIND_DATAW,
    cluster_size: u64,
    deduplicate_hard_links: bool,
) -> Option<DirEntryInfo> {
    let name_len = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    let name_slice = &data.cFileName[..name_len];

    // Skip "." and ".." without allocating.
    if (name_len == 1 && name_slice[0] == b'.' as u16)
        || (name_len == 2 && name_slice[0] == b'.' as u16 && name_slice[1] == b'.' as u16)
    {
        return None;
    }

    // Keep the exact OS name for building child paths: NTFS allows unpaired UTF-16 surrogates,
    // which a lossy display string would turn into U+FFFD (making the path unopenable).
    let os_name = OsString::from_wide(name_slice);
    let name = os_name.to_string_lossy().into_owned();

    let attrs = data.dwFileAttributes;
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let reparse_tag = if is_reparse { data.dwReserved0 } else { 0 };
    let is_wof = is_reparse && reparse_tag == IO_REPARSE_TAG_WOF;
    let is_cloud = (attrs
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN))
        != 0
        || (is_reparse && is_cloud_reparse_tag(reparse_tag));

    let mut flags = NodeFlags::empty();
    if is_dir {
        flags |= NodeFlags::DIRECTORY;
    }
    if (attrs & FILE_ATTRIBUTE_HIDDEN) != 0 {
        flags |= NodeFlags::HIDDEN;
    }
    if (attrs & FILE_ATTRIBUTE_SYSTEM) != 0 {
        flags |= NodeFlags::SYSTEM;
    }
    if (attrs & FILE_ATTRIBUTE_COMPRESSED) != 0 || is_wof {
        flags |= NodeFlags::COMPRESSED;
    }
    if (attrs & FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
        flags |= NodeFlags::SPARSE;
    }
    if is_reparse {
        flags |= NodeFlags::REPARSE_POINT;
    }
    if is_cloud {
        flags |= NodeFlags::CLOUD_PLACEHOLDER;
    }

    let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
        | (data.ftLastWriteTime.dwLowDateTime as u64);
    let mtime = filetime_to_unix_secs(ft);

    if is_dir {
        let child_path = parent_dir.join(&os_name);
        return Some(DirEntryInfo {
            name,
            full_path: Some(child_path),
            logical_size: 0,
            allocated_size: 0,
            mtime,
            flags,
            hard_link_key: None,
        });
    }

    let logical_size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
    let needs_exact_alloc = flags.intersects(
        NodeFlags::COMPRESSED | NodeFlags::SPARSE | NodeFlags::CLOUD_PLACEHOLDER,
    );

    let mut child_extended_wide: Option<Vec<u16>> = None;

    let allocated_size = if logical_size == 0 {
        0
    } else if needs_exact_alloc {
        let wide = child_extended_wide
            .get_or_insert_with(|| make_extended_wide_path(&parent_dir.join(&os_name)));
        match query_compressed_file_size(wide) {
            Some(sz) => sz,
            None if is_cloud => 0,
            None => align_to_cluster(logical_size, cluster_size),
        }
    } else {
        align_to_cluster(logical_size, cluster_size)
    };

    let hard_link_key = if deduplicate_hard_links
        && logical_size > 0
        && !is_reparse
        && !is_cloud
    {
        let wide = child_extended_wide
            .get_or_insert_with(|| make_extended_wide_path(&parent_dir.join(&os_name)));
        query_hard_link_key(wide)
    } else {
        None
    };

    Some(DirEntryInfo {
        name,
        full_path: None,
        logical_size,
        allocated_size,
        mtime,
        flags,
        hard_link_key,
    })
}

fn query_compressed_file_size(extended_wide_path: &[u16]) -> Option<u64> {
    let mut high: u32 = 0;
    // SAFETY: `extended_wide_path` is NUL-terminated UTF-16.
    let low = unsafe { GetCompressedFileSizeW(extended_wide_path.as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE {
        let err = unsafe { GetLastError() };
        if err != 0 {
            return None;
        }
    }
    Some(((high as u64) << 32) | (low as u64))
}

fn query_hard_link_key(extended_wide_path: &[u16]) -> Option<(u64, u64)> {
    // SAFETY: Metadata-only open (`dwDesiredAccess = 0`) with `FILE_FLAG_OPEN_REPARSE_POINT`
    // avoids antivirus scans, read-permission errors, and cloud placeholder hydration.
    let handle = unsafe {
        CreateFileW(
            extended_wide_path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let handle = OwnedHandle(handle);

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: Valid handle and output struct.
    let ok = unsafe { GetFileInformationByHandle(handle.0, &mut info) };
    if ok != 0 && info.nNumberOfLinks > 1 {
        let file_index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
        Some((info.dwVolumeSerialNumber as u64, file_index))
    } else {
        None
    }
}

#[inline]
fn align_to_cluster(size: u64, cluster_size: u64) -> u64 {
    if size == 0 {
        return 0;
    }
    let unit = cluster_size.max(512);
    size.div_ceil(unit).saturating_mul(unit)
}

fn make_extended_search_pattern(dir: &Path) -> Vec<u16> {
    let mut wide = to_extended_wide(dir);
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    wide.push(b'*' as u16);
    wide.push(0);
    wide
}

fn make_extended_wide_path(path: &Path) -> Vec<u16> {
    let mut wide = to_extended_wide(path);
    wide.push(0);
    wide
}

/// Converts `path` to an extended-length (`\\?\` / `\\?\UNC\`) UTF-16 path without a NUL.
///
/// Works on raw UTF-16 end to end so names that are not valid Unicode survive unchanged.
fn to_extended_wide(path: &Path) -> Vec<u16> {
    const EXT: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if raw.starts_with(&EXT) {
        return raw;
    }

    // Resolve `.` / `..` / relative paths via GetFullPathNameW without following symlinks,
    // because Win32 `\\?\` extended paths disable kernel path normalization.
    let full = resolve_win32_full_path(&raw).unwrap_or_else(|| {
        raw.iter()
            .map(|&c| if c == b'/' as u16 { b'\\' as u16 } else { c })
            .collect()
    });

    if full.starts_with(&EXT) {
        return full;
    }
    let mut out: Vec<u16> = Vec::with_capacity(full.len() + 8);
    if full.starts_with(&[b'\\' as u16, b'\\' as u16]) {
        out.extend(r"\\?\UNC\".encode_utf16());
        out.extend_from_slice(&full[2..]);
    } else {
        out.extend_from_slice(&EXT);
        out.extend_from_slice(&full);
    }
    out
}

fn resolve_win32_full_path(raw: &[u16]) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = raw.to_vec();
    wide.push(0);

    // SAFETY: Query required buffer length first.
    let needed = unsafe {
        GetFullPathNameW(wide.as_ptr(), 0, std::ptr::null_mut(), std::ptr::null_mut())
    };
    if needed == 0 {
        return None;
    }

    let mut buf = vec![0u16; needed as usize + 1];
    // SAFETY: `buf` is allocated to at least `needed` UTF-16 code units.
    let written = unsafe {
        GetFullPathNameW(
            wide.as_ptr(),
            buf.len() as u32,
            buf.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    if written == 0 || (written as usize) > buf.len() {
        return None;
    }
    buf.truncate(written as usize);
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(w: &[u16]) -> String {
        String::from_utf16_lossy(w)
    }

    #[test]
    fn builds_extended_paths() {
        assert_eq!(s(&to_extended_wide(Path::new(r"C:\Data\x"))), r"\\?\C:\Data\x");
        assert_eq!(
            s(&to_extended_wide(Path::new(r"\\server\share\dir"))),
            r"\\?\UNC\server\share\dir"
        );
        assert_eq!(s(&to_extended_wide(Path::new(r"\\?\D:\a"))), r"\\?\D:\a");
        let pat = make_extended_search_pattern(Path::new(r"E:\"));
        assert_eq!(s(&pat[..pat.len() - 1]), r"\\?\E:\*");
    }

    #[test]
    fn preserves_unpaired_surrogates() {
        use std::os::windows::ffi::OsStringExt;
        let name: Vec<u16> = vec![b'a' as u16, 0xD800, b'b' as u16];
        let path = Path::new(r"C:\t").join(OsString::from_wide(&name));
        let wide = to_extended_wide(&path);
        assert!(wide.windows(3).any(|w| w == name.as_slice()));
    }
}
