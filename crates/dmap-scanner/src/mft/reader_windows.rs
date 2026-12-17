//! Windows raw NTFS `$MFT` volume reader with pipelined chunk I/O and parallel record parsing.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};

use dmap_core::{DmapError, Result, VolumeInfo};
use tracing::{debug, warn};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, ERROR_MORE_DATA, GENERIC_READ,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_BEGIN, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadFile, SetFilePointerEx,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_GET_RETRIEVAL_POINTERS, NTFS_VOLUME_DATA_BUFFER,
    STARTING_VCN_INPUT_BUFFER,
};

use crate::mft::parser::{
    ATTR_DATA, DataRun, MftParseConfig, ParsedMftRecord, apply_fixup, extract_unnamed_data_runs,
    parse_mft_record,
};
use crate::progress::{ProgressTracker, ScanPhase};

/// NTFS volume geometry retrieved via `FSCTL_GET_NTFS_VOLUME_DATA`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NtfsVolumeGeometry {
    pub bytes_per_sector: u32,
    pub bytes_per_cluster: u32,
    pub bytes_per_file_record: u32,
    pub mft_valid_data_length: u64,
    pub mft_start_lcn: u64,
}

impl NtfsVolumeGeometry {
    #[inline]
    pub fn total_mft_records(&self) -> u64 {
        if self.bytes_per_file_record == 0 {
            0
        } else {
            self.mft_valid_data_length / (self.bytes_per_file_record as u64)
        }
    }
}

/// Output from raw `$MFT` reading & parallel parsing.
pub(crate) struct RawMftParseOutput {
    pub worker_batches: Vec<Vec<ParsedMftRecord>>,
    pub total_records: u64,
    pub used_records: u64,
}

/// RAII wrapper around a Win32 `HANDLE` so cancellation or errors never leak OS handles.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn open_raw_volume(device_path: &str) -> Result<Self> {
        let wide = str_to_wide_nul(device_path);
        // SAFETY: `wide` is NUL-terminated UTF-16; handle is validated and owned by `OwnedHandle`.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_SEQUENTIAL_SCAN,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            let raw = unsafe { GetLastError() };
            if raw == ERROR_ACCESS_DENIED {
                return Err(DmapError::ElevationRequired {
                    target: device_path.to_string(),
                });
            }
            return Err(DmapError::io(device_path, err));
        }
        Ok(Self(handle))
    }

    fn open_mft_for_extents(mount_point: &Path) -> Option<Self> {
        let mft_path = mount_point.join("$MFT");
        let mut wide: Vec<u16> = mft_path.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    #[inline]
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: Valid owned handle closed exactly once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct MftChunk {
    start_record_index: u64,
    data: Vec<u8>,
}

/// Reads the entire `$MFT` stream of `volume` using pipelined sequential I/O and parses all
/// in-use MFT records in parallel across worker threads.
pub(crate) fn read_and_parse_mft(
    volume: &VolumeInfo,
    include_ads: bool,
    chunk_size: usize,
    max_threads: Option<usize>,
    cancel: &AtomicBool,
    tracker: &ProgressTracker,
) -> Result<RawMftParseOutput> {
    let device_path = volume
        .device_path
        .as_deref()
        .ok_or_else(|| DmapError::UnsupportedFileSystem {
            target: volume.mount_point.display().to_string(),
            fs_type: volume.fs_type.to_string(),
        })?;

    let vol_handle = OwnedHandle::open_raw_volume(device_path)?;
    let geom = query_ntfs_volume_data(&vol_handle, device_path)?;

    if geom.bytes_per_file_record < 512 || geom.bytes_per_cluster == 0 || geom.bytes_per_sector == 0
    {
        return Err(DmapError::UnsupportedFileSystem {
            target: device_path.to_string(),
            fs_type: "invalid NTFS geometry".to_string(),
        });
    }

    let total_records = geom.total_mft_records();
    tracker.set_mft_total(total_records);
    tracker.emit_force(ScanPhase::ReadingMft);

    let extents = resolve_mft_extents(&vol_handle, &volume.mount_point, &geom)?;
    debug!(
        device = %device_path,
        total_records,
        mft_bytes = geom.mft_valid_data_length,
        record_size = geom.bytes_per_file_record,
        cluster_size = geom.bytes_per_cluster,
        extent_count = extents.len(),
        "resolved NTFS $MFT geometry and extents"
    );

    let worker_count = resolve_worker_count(max_threads);
    let record_size = geom.bytes_per_file_record as usize;
    let align = (geom.bytes_per_cluster as usize).max(record_size).max(4096);
    let aligned_chunk_bytes = chunk_size
        .clamp(256 * 1024, 16 * 1024 * 1024)
        .div_ceil(align)
        * align;

    let parse_cfg = MftParseConfig {
        bytes_per_sector: geom.bytes_per_sector,
        bytes_per_cluster: geom.bytes_per_cluster,
        include_ads,
        collect_attr_list: false,
    };

    // Bounded channel caps in-flight raw MFT buffer RAM to ~ (worker_count * 2 * chunk_size).
    let channel_bound = (worker_count * 2).clamp(4, 16);
    let (tx, rx) = mpsc::sync_channel::<MftChunk>(channel_bound);
    let shared_rx = Mutex::new(rx);

    let mut worker_batches: Vec<Vec<ParsedMftRecord>> = Vec::with_capacity(worker_count);
    let mut reader_result: Result<()> = Ok(());

    std::thread::scope(|scope| {
        // Spawn parallel MFT record parser workers.
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let rx_ref = &shared_rx;
            handles.push(scope.spawn(move || {
                let mut local_records: Vec<ParsedMftRecord> = Vec::with_capacity(16_384);
                let mut used_count: u64 = 0;

                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let chunk = {
                        let guard = rx_ref.lock().expect("mft rx mutex poisoned");
                        guard.recv()
                    };
                    let Ok(mut chunk) = chunk else {
                        break;
                    };

                    let mut batch_files: u64 = 0;
                    let mut batch_dirs: u64 = 0;
                    let mut batch_bytes: u64 = 0;
                    let mut batch_logical: u64 = 0;
                    let count_in_chunk = (chunk.data.len() / record_size) as u64;

                    for (idx, slot) in chunk.data.chunks_exact_mut(record_size).enumerate() {
                        let rec_index = chunk.start_record_index + idx as u64;
                        if let Some(parsed) = parse_mft_record(slot, rec_index, parse_cfg) {
                            used_count += 1;
                            if parsed.base_frn == 0 {
                                if parsed.is_directory {
                                    batch_dirs += 1;
                                } else {
                                    batch_files += 1;
                                    batch_bytes = batch_bytes.saturating_add(parsed.allocated_size);
                                    batch_logical =
                                        batch_logical.saturating_add(parsed.logical_size);
                                }
                            }
                            local_records.push(parsed);
                        }
                    }

                    tracker.add_mft_batch(
                        count_in_chunk,
                        batch_files,
                        batch_dirs,
                        batch_bytes,
                        batch_logical,
                    );
                    tracker.maybe_emit(ScanPhase::ReadingMft);
                }

                (local_records, used_count)
            }));
        }

        // Run sequential extent reader on the current thread (keeps OwnedHandle non-Send safe).
        reader_result = stream_mft_extents(
            &vol_handle,
            &geom,
            &extents,
            aligned_chunk_bytes,
            cancel,
            &tx,
        );
        // Close channel so parser workers finish draining cleanly.
        drop(tx);

        let mut total_used: u64 = 0;
        for h in handles {
            if let Ok((batch, used)) = h.join() {
                total_used += used;
                worker_batches.push(batch);
            }
        }
        let _ = total_used;
    });

    // Drop volume handle explicitly before returning.
    drop(vol_handle);

    if cancel.load(Ordering::Relaxed) {
        return Err(DmapError::ScanCancelled);
    }
    reader_result?;

    let used_records: u64 = worker_batches.iter().map(|b| b.len() as u64).sum();
    Ok(RawMftParseOutput {
        worker_batches,
        total_records,
        used_records,
    })
}

fn query_ntfs_volume_data(handle: &OwnedHandle, target: &str) -> Result<NtfsVolumeGeometry> {
    let mut vol_data: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
    let mut bytes_returned: u32 = 0;

    // SAFETY: `vol_data` is a properly aligned NTFS_VOLUME_DATA_BUFFER output struct.
    let ok = unsafe {
        DeviceIoControl(
            handle.raw(),
            FSCTL_GET_NTFS_VOLUME_DATA,
            std::ptr::null(),
            0,
            (&mut vol_data as *mut NTFS_VOLUME_DATA_BUFFER).cast(),
            std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(DmapError::io(target, err));
    }

    Ok(NtfsVolumeGeometry {
        bytes_per_sector: vol_data.BytesPerSector,
        bytes_per_cluster: vol_data.BytesPerCluster,
        bytes_per_file_record: vol_data.BytesPerFileRecordSegment,
        mft_valid_data_length: vol_data.MftValidDataLength.max(0) as u64,
        mft_start_lcn: vol_data.MftStartLcn.max(0) as u64,
    })
}

/// Resolves all fragmented disk extents of `$MFT`.
///
/// Tries `FSCTL_GET_RETRIEVAL_POINTERS` on `<mount>\$MFT` first; if unavailable, falls back
/// to reading Record 0 directly at `mft_start_lcn` and decoding its `$DATA` (and any
/// `$ATTRIBUTE_LIST` extension) data runs.
fn resolve_mft_extents(
    vol_handle: &OwnedHandle,
    mount_point: &Path,
    geom: &NtfsVolumeGeometry,
) -> Result<Vec<DataRun>> {
    if let Some(mft_handle) = OwnedHandle::open_mft_for_extents(mount_point)
        && let Ok(extents) = query_retrieval_pointers(&mft_handle)
        && !extents.is_empty()
    {
        return Ok(extents);
    }

    debug!("falling back to Record 0 $DATA runlist decoding for $MFT extents");
    let runs = extract_mft_extents_from_record_zero(vol_handle, geom)?;
    if !runs.is_empty() {
        return Ok(runs);
    }

    // Ultimate fallback: treat `$MFT` as a single contiguous run starting at `mft_start_lcn`.
    warn!("using contiguous fallback extent for $MFT");
    let clusters = geom
        .mft_valid_data_length
        .div_ceil(geom.bytes_per_cluster as u64);
    Ok(vec![DataRun {
        vcn: 0,
        lcn: Some(geom.mft_start_lcn),
        cluster_count: clusters,
    }])
}

fn query_retrieval_pointers(file_handle: &OwnedHandle) -> Result<Vec<DataRun>> {
    let mut extents: Vec<DataRun> = Vec::new();
    let mut start_vcn: i64 = 0;
    // 8-byte aligned output buffer holding up to ~4095 extents per ioctl call.
    let mut out_buf = vec![0u64; 8192];

    loop {
        let input = STARTING_VCN_INPUT_BUFFER {
            StartingVcn: start_vcn,
        };
        let mut bytes_returned: u32 = 0;

        // SAFETY: `input` and `out_buf` are valid aligned buffers.
        let ok = unsafe {
            DeviceIoControl(
                file_handle.raw(),
                FSCTL_GET_RETRIEVAL_POINTERS,
                (&input as *const STARTING_VCN_INPUT_BUFFER).cast(),
                std::mem::size_of::<STARTING_VCN_INPUT_BUFFER>() as u32,
                out_buf.as_mut_ptr().cast(),
                (out_buf.len() * std::mem::size_of::<u64>()) as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        let last_err = if ok == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };

        if ok == 0 && last_err != ERROR_MORE_DATA {
            if last_err == ERROR_HANDLE_EOF {
                break;
            }
            return Err(DmapError::Io {
                path: None,
                source: std::io::Error::from_raw_os_error(last_err as i32),
            });
        }

        let byte_view =
            // SAFETY: Viewing initialized `Vec<u64>` as bytes.
            unsafe { std::slice::from_raw_parts(out_buf.as_ptr().cast::<u8>(), bytes_returned as usize) };
        if byte_view.len() < 16 {
            break;
        }

        let extent_count =
            u32::from_le_bytes([byte_view[0], byte_view[1], byte_view[2], byte_view[3]]) as usize;
        let mut cur_vcn = i64::from_le_bytes(byte_view[8..16].try_into().unwrap_or([0; 8]));

        let mut offset = 16usize;
        for _ in 0..extent_count {
            if offset + 16 > byte_view.len() {
                break;
            }
            let next_vcn =
                i64::from_le_bytes(byte_view[offset..offset + 8].try_into().unwrap_or([0; 8]));
            let lcn_raw = i64::from_le_bytes(
                byte_view[offset + 8..offset + 16]
                    .try_into()
                    .unwrap_or([0; 8]),
            );
            offset += 16;

            let cluster_count = next_vcn.saturating_sub(cur_vcn).max(0) as u64;
            let lcn = if lcn_raw < 0 {
                None
            } else {
                Some(lcn_raw as u64)
            };
            if cluster_count > 0 {
                extents.push(DataRun {
                    vcn: cur_vcn.max(0) as u64,
                    lcn,
                    cluster_count,
                });
            }
            cur_vcn = next_vcn;
        }

        if ok != 0 {
            break;
        }
        start_vcn = cur_vcn;
    }

    Ok(extents)
}

fn extract_mft_extents_from_record_zero(
    vol_handle: &OwnedHandle,
    geom: &NtfsVolumeGeometry,
) -> Result<Vec<DataRun>> {
    let rec_size = geom.bytes_per_file_record as usize;
    let sector = geom.bytes_per_sector as usize;
    let read_len = rec_size.div_ceil(sector) * sector;
    let rec0_offset = geom.mft_start_lcn.saturating_mul(geom.bytes_per_cluster as u64);

    let mut buf = vec![0u8; read_len];
    read_exact_at(vol_handle, rec0_offset, &mut buf)?;

    let mut rec0 = buf[..rec_size].to_vec();
    if !apply_fixup(&mut rec0, geom.bytes_per_sector) {
        return Err(DmapError::InvalidMftRecord {
            record_index: 0,
            reason: "Record 0 failed signature/USA fixup validation".into(),
        });
    }

    let mut all_runs = extract_unnamed_data_runs(&rec0);

    // Check if Record 0 has an $ATTRIBUTE_LIST pointing to extension records with more $DATA runs.
    let mut rec0_copy = buf[..rec_size].to_vec();
    let cfg = MftParseConfig {
        bytes_per_sector: geom.bytes_per_sector,
        bytes_per_cluster: geom.bytes_per_cluster,
        include_ads: false,
        collect_attr_list: true,
    };
    if let Some(parsed0) = parse_mft_record(&mut rec0_copy, 0, cfg)
        && parsed0.has_attribute_list
    {
        let mut seen_ext_frns: Vec<u64> = Vec::new();
        for entry in parsed0.attr_list_entries {
            if entry.attr_type == ATTR_DATA
                && entry.target_frn != 0
                && !seen_ext_frns.contains(&entry.target_frn)
            {
                seen_ext_frns.push(entry.target_frn);
                if let Some(byte_off) = frn_to_volume_offset(entry.target_frn, geom, &all_runs) {
                    let mut ext_buf = vec![0u8; read_len];
                    if read_exact_at(vol_handle, byte_off, &mut ext_buf).is_ok() {
                        let mut ext_rec = ext_buf[..rec_size].to_vec();
                        if apply_fixup(&mut ext_rec, geom.bytes_per_sector) {
                            all_runs.extend(extract_unnamed_data_runs(&ext_rec));
                        }
                    }
                }
            }
        }
    }

    all_runs.sort_by_key(|r| r.vcn);
    Ok(all_runs)
}

fn frn_to_volume_offset(
    frn: u64,
    geom: &NtfsVolumeGeometry,
    runs: &[DataRun],
) -> Option<u64> {
    let mft_byte_off = frn.checked_mul(geom.bytes_per_file_record as u64)?;
    let cluster_size = geom.bytes_per_cluster as u64;
    let target_vcn = mft_byte_off / cluster_size;
    let within_cluster = mft_byte_off % cluster_size;

    for run in runs {
        if target_vcn >= run.vcn && target_vcn < run.vcn.saturating_add(run.cluster_count) {
            let lcn = run.lcn?;
            let disk_cluster = lcn.saturating_add(target_vcn - run.vcn);
            return Some(disk_cluster.saturating_mul(cluster_size) + within_cluster);
        }
    }
    None
}

fn stream_mft_extents(
    vol_handle: &OwnedHandle,
    geom: &NtfsVolumeGeometry,
    extents: &[DataRun],
    chunk_bytes: usize,
    cancel: &AtomicBool,
    tx: &mpsc::SyncSender<MftChunk>,
) -> Result<()> {
    let cluster_size = geom.bytes_per_cluster as u64;
    let record_size = geom.bytes_per_file_record as usize;
    let mut remaining_mft_bytes = geom.mft_valid_data_length;
    let mut current_record_index: u64 = 0;
    let mut carry: Vec<u8> = Vec::new();

    for extent in extents {
        if remaining_mft_bytes == 0 || cancel.load(Ordering::Relaxed) {
            break;
        }

        let extent_bytes = extent
            .cluster_count
            .saturating_mul(cluster_size)
            .min(remaining_mft_bytes);
        remaining_mft_bytes = remaining_mft_bytes.saturating_sub(extent_bytes);

        let Some(lcn) = extent.lcn else {
            // Sparse extent inside $MFT: advance record index cleanly.
            let total_skipped = (carry.len() as u64).saturating_add(extent_bytes);
            carry.clear();
            current_record_index =
                current_record_index.saturating_add(total_skipped / record_size as u64);
            continue;
        };

        let mut disk_offset = lcn.saturating_mul(cluster_size);
        let mut extent_left = extent_bytes;

        while extent_left > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(DmapError::ScanCancelled);
            }

            let to_read = (extent_left as usize).min(chunk_bytes);
            // Raw volume reads must be sector-aligned.
            let sector = geom.bytes_per_sector as usize;
            let aligned_read = to_read.div_ceil(sector) * sector;

            let mut buf = vec![0u8; carry.len() + aligned_read];
            if !carry.is_empty() {
                buf[..carry.len()].copy_from_slice(&carry);
            }

            let carry_len = carry.len();
            read_exact_at(vol_handle, disk_offset, &mut buf[carry_len..])?;

            // Trim any sector-alignment padding beyond `to_read`.
            buf.truncate(carry_len + to_read);
            carry.clear();

            let complete_len = (buf.len() / record_size) * record_size;
            if complete_len < buf.len() {
                carry.extend_from_slice(&buf[complete_len..]);
                buf.truncate(complete_len);
            }

            let records_in_buf = (complete_len / record_size) as u64;
            if records_in_buf > 0 {
                let chunk = MftChunk {
                    start_record_index: current_record_index,
                    data: buf,
                };
                current_record_index = current_record_index.saturating_add(records_in_buf);
                if tx.send(chunk).is_err() {
                    return Ok(());
                }
            }

            disk_offset = disk_offset.saturating_add(to_read as u64);
            extent_left = extent_left.saturating_sub(to_read as u64);
        }
    }

    Ok(())
}

fn read_exact_at(handle: &OwnedHandle, offset: u64, mut dst: &mut [u8]) -> Result<()> {
    let mut new_pos: i64 = 0;
    // SAFETY: Valid volume handle and `i64` offset output.
    let seek_ok = unsafe { SetFilePointerEx(handle.raw(), offset as i64, &mut new_pos, FILE_BEGIN) };
    if seek_ok == 0 {
        return Err(DmapError::from(std::io::Error::last_os_error()));
    }

    while !dst.is_empty() {
        let mut bytes_read: u32 = 0;
        let to_read = dst.len().min(u32::MAX as usize) as u32;
        // SAFETY: `dst` has at least `to_read` writable bytes.
        let ok = unsafe {
            ReadFile(
                handle.raw(),
                dst.as_mut_ptr(),
                to_read,
                &mut bytes_read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(DmapError::from(std::io::Error::last_os_error()));
        }
        if bytes_read == 0 {
            return Err(DmapError::from(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "unexpected EOF while reading raw NTFS volume",
            )));
        }
        dst = &mut dst[bytes_read as usize..];
    }

    Ok(())
}

fn resolve_worker_count(max_threads: Option<usize>) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let default_workers = cpus.clamp(2, 12);
    max_threads
        .map(|n| n.clamp(1, 32))
        .unwrap_or(default_workers)
}

fn str_to_wide_nul(s: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = std::ffi::OsStr::new(s).encode_wide().collect();
    wide.push(0);
    wide
}
