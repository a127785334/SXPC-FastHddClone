//! Windows 實體硬碟底層存取層 (Direct Raw I/O、磁碟區鎖定卸載、S.M.A.R.T.、WinPE 偵測)。

use super::{BlockDevice, BusType, DiskInfo, SmartHealthStatus};
use crate::error::CloneError;
use crate::partition::analyze_partition_table;
use crate::text_zhtw::{from_utf16_trimmed, to_utf16_null};
use std::ffi::CStr;
use std::io;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeNvme, BusTypeSas, BusTypeSata, BusTypeScsi, BusTypeUsb, BusTypeVirtual,
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FlushFileBuffers, ReadFile,
    SetFilePointerEx, WriteFile, FILE_BEGIN, FILE_FLAG_NO_BUFFERING, FILE_SHARE_READ,
    FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageAccessAlignmentProperty, StorageDeviceProperty, DISK_GEOMETRY_EX,
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, FSCTL_UNLOCK_VOLUME,
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_PREDICT_FAILURE,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PREDICT_FAILURE, STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::DeviceIoControl;

const MAX_PHYSICAL_DRIVES: u32 = 32;

/// 判斷目前是否執行於 Windows PE (`MiniNT`) 救援環境。
pub fn is_winpe_environment() -> bool {
    let subkey = to_utf16_null(r"SYSTEM\CurrentControlSet\Control\MiniNT");
    let mut hkey: HKEY = null_mut();
    // SAFETY: 傳入有效 null-terminated UTF-16 路徑與輸出指標。
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status == 0 {
        unsafe {
            RegCloseKey(hkey);
        }
        true
    } else {
        false
    }
}

/// 判斷目前程序是否具備系統管理員 (Elevated) 權限。
pub fn is_running_as_admin() -> bool {
    let mut token: HANDLE = null_mut();
    // SAFETY: 查詢當前程序的存取權杖提升狀態。
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// 偵測目前執行中 Windows 目錄所在的實體磁碟編號（例如 `C:` 對應 `0`）。
pub fn detect_system_disk_number() -> Option<u32> {
    let mut win_dir = [0u16; 260];
    let len = unsafe { GetWindowsDirectoryW(win_dir.as_mut_ptr(), win_dir.len() as u32) };
    if len < 2 {
        return None;
    }
    let dir_str = from_utf16_trimmed(&win_dir[..len as usize]);
    let drive_letter = dir_str.chars().next()?;
    let vol_path = format!(r"\\.\{}:", drive_letter);
    let handle = open_raw_handle(&vol_path, false, false).ok()?;
    let disk_num = query_volume_first_disk_number(handle);
    unsafe {
        CloseHandle(handle);
    }
    disk_num
}

fn open_raw_handle(path: &str, write: bool, no_buffering: bool) -> Result<HANDLE, CloneError> {
    let wide = to_utf16_null(path);
    let access = if write {
        GENERIC_READ | GENERIC_WRITE
    } else {
        GENERIC_READ
    };
    let flags = if no_buffering {
        FILE_FLAG_NO_BUFFERING
    } else {
        0
    };
    // SAFETY: 開啟實體磁碟或磁碟區控制代碼，若失敗立刻轉譯 GetLastError。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let code = unsafe { GetLastError() };
        let err = io::Error::from_raw_os_error(code as i32);
        if code == ERROR_ACCESS_DENIED {
            return Err(CloneError::AccessDenied(format!(
                "無法開啟 {}（請以系統管理員身分執行）",
                path
            )));
        }
        return Err(CloneError::io(format!("開啟裝置 {}", path), err));
    }
    Ok(handle)
}

fn query_volume_first_disk_number(vol_handle: HANDLE) -> Option<u32> {
    let mut extents: VOLUME_DISK_EXTENTS = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            vol_handle,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            &mut extents as *mut _ as *mut _,
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok != 0 && extents.NumberOfDiskExtents > 0 {
        Some(extents.Extents[0].DiskNumber)
    } else {
        None
    }
}

fn query_volume_belongs_to_disk(vol_handle: HANDLE, target_disk: u32) -> bool {
    let mut buf = vec![0u8; 4096];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            vol_handle,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 || returned < 8 {
        return false;
    }
    let count = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    // DISK_EXTENT 每筆 24 bytes，起始偏移 8
    for i in 0..count {
        let off = 8 + i * 24;
        if off + 4 > buf.len() {
            break;
        }
        let disk_no = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
        if disk_no == target_disk {
            return true;
        }
    }
    false
}

fn read_cstr_at(buf: &[u8], offset: u32) -> String {
    let idx = offset as usize;
    if idx == 0 || idx >= buf.len() {
        return String::new();
    }
    let end = buf[idx..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| idx + p)
        .unwrap_or(buf.len());
    CStr::from_bytes_with_nul(&buf[idx..=end.min(buf.len() - 1)])
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_else(|_| String::from_utf8_lossy(&buf[idx..end]).trim().to_string())
}

fn map_bus_type(raw: i32) -> BusType {
    match raw {
        x if x == BusTypeNvme => BusType::Nvme,
        x if x == BusTypeSata => BusType::Sata,
        x if x == BusTypeSas => BusType::Sas,
        x if x == BusTypeUsb => BusType::Usb,
        x if x == BusTypeScsi => BusType::Scsi,
        x if x == BusTypeAta => BusType::Ata,
        x if x == BusTypeVirtual => BusType::Virtual,
        _ => BusType::Unknown,
    }
}

fn query_disk_geometry(handle: HANDLE) -> Result<(u64, u32), CloneError> {
    let mut geom: DISK_GEOMETRY_EX = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            null(),
            0,
            &mut geom as *mut _ as *mut _,
            size_of::<DISK_GEOMETRY_EX>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(CloneError::io(
            "查詢磁碟幾何容量",
            io::Error::from_raw_os_error(code as i32),
        ));
    }
    let size = geom.DiskSize as u64;
    let bps = geom.Geometry.BytesPerSector.max(512);
    Ok((size, bps))
}

fn query_device_descriptor(handle: HANDLE) -> (String, String, BusType, bool) {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = vec![0u8; 4096];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const _,
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 || (returned as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return (
            "未知磁碟".to_string(),
            String::new(),
            BusType::Unknown,
            false,
        );
    }

    let desc = unsafe { &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    let vendor = read_cstr_at(&buf[..returned as usize], desc.VendorIdOffset);
    let product = read_cstr_at(&buf[..returned as usize], desc.ProductIdOffset);
    let serial = read_cstr_at(&buf[..returned as usize], desc.SerialNumberOffset);
    let model = match (vendor.is_empty(), product.is_empty()) {
        (false, false) => format!("{} {}", vendor, product),
        (true, false) => product,
        (false, true) => vendor,
        (true, true) => "未知型號磁碟".to_string(),
    };
    let bus = map_bus_type(desc.BusType);
    let removable = desc.RemovableMedia != 0;
    (model, serial, bus, removable)
}

fn query_alignment_descriptor(handle: HANDLE, fallback_lss: u32) -> (u32, u32) {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAccessAlignmentProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc: STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const _,
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut desc as *mut _ as *mut _,
            size_of::<STORAGE_ACCESS_ALIGNMENT_DESCRIPTOR>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return (fallback_lss, fallback_lss.max(4096));
    }
    let logical = if desc.BytesPerLogicalSector >= 512 {
        desc.BytesPerLogicalSector
    } else {
        fallback_lss
    };
    let physical = if desc.BytesPerPhysicalSector >= logical {
        desc.BytesPerPhysicalSector
    } else {
        logical
    };
    (logical, physical)
}

fn query_smart_health(handle: HANDLE) -> SmartHealthStatus {
    let mut pred: STORAGE_PREDICT_FAILURE = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_PREDICT_FAILURE,
            null(),
            0,
            &mut pred as *mut _ as *mut _,
            size_of::<STORAGE_PREDICT_FAILURE>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return SmartHealthStatus::Unavailable;
    }
    if pred.PredictFailure != 0 {
        SmartHealthStatus::Critical("S.M.A.R.T. 預測硬碟即將故障，請立即備份資料！".to_string())
    } else {
        SmartHealthStatus::Healthy
    }
}

/// 持有目標實體磁碟上所有已鎖定且已卸載磁碟區控制代碼的 RAII 守衛。
struct LockedVolumeGuard {
    handles: Vec<HANDLE>,
}

impl LockedVolumeGuard {
    fn lock_and_dismount_disk(disk_number: u32) -> Result<Self, CloneError> {
        let mut handles = Vec::new();
        let mut vol_name = [0u16; 260];
        let find = unsafe { FindFirstVolumeW(vol_name.as_mut_ptr(), vol_name.len() as u32) };
        if find == INVALID_HANDLE_VALUE {
            return Ok(Self { handles });
        }

        loop {
            let raw_name = from_utf16_trimmed(&vol_name);
            let trimmed = raw_name.trim_end_matches('\\');
            if !trimmed.is_empty() {
                if let Ok(vh) = open_raw_handle(trimmed, true, false) {
                    if query_volume_belongs_to_disk(vh, disk_number) {
                        let mut ret = 0u32;
                        let locked = unsafe {
                            DeviceIoControl(
                                vh,
                                FSCTL_LOCK_VOLUME,
                                null(),
                                0,
                                null_mut(),
                                0,
                                &mut ret,
                                null_mut(),
                            )
                        };
                        if locked == 0 {
                            let code = unsafe { GetLastError() };
                            unsafe {
                                CloseHandle(vh);
                                FindVolumeClose(find);
                            }
                            return Err(CloneError::SafetyBlocked(format!(
                                "無法鎖定目標磁碟上的磁碟區 {}（錯誤碼 {}），請關閉檔案總管或背景程式後重試。",
                                trimmed, code
                            )));
                        }
                        unsafe {
                            DeviceIoControl(
                                vh,
                                FSCTL_DISMOUNT_VOLUME,
                                null(),
                                0,
                                null_mut(),
                                0,
                                &mut ret,
                                null_mut(),
                            );
                        }
                        handles.push(vh);
                    } else {
                        unsafe {
                            CloseHandle(vh);
                        }
                    }
                }
            }

            let next =
                unsafe { FindNextVolumeW(find, vol_name.as_mut_ptr(), vol_name.len() as u32) };
            if next == 0 {
                break;
            }
        }

        unsafe {
            FindVolumeClose(find);
        }
        Ok(Self { handles })
    }
}

impl Drop for LockedVolumeGuard {
    fn drop(&mut self) {
        let mut ret = 0u32;
        for h in self.handles.drain(..) {
            unsafe {
                DeviceIoControl(
                    h,
                    FSCTL_UNLOCK_VOLUME,
                    null(),
                    0,
                    null_mut(),
                    0,
                    &mut ret,
                    null_mut(),
                );
                CloseHandle(h);
            }
        }
    }
}

/// Windows 實體硬碟 Direct Raw I/O 裝置（`\\.\PhysicalDriveN`）。
pub struct WindowsRawDisk {
    handle: HANDLE,
    io_lock: Mutex<()>,
    size_bytes: u64,
    logical_sector_size: u32,
    physical_sector_size: u32,
    writable: bool,
    _locked_volumes: Option<LockedVolumeGuard>,
}

// SAFETY: HANDLE 僅透過 io_lock 互斥保護進行 SetFilePointerEx + ReadFile/WriteFile。
unsafe impl Send for WindowsRawDisk {}
unsafe impl Sync for WindowsRawDisk {}

impl WindowsRawDisk {
    /// 以唯讀 Direct I/O 開啟實體磁碟（或磁碟機代號）。
    pub fn open_readonly(path: &str) -> Result<Self, CloneError> {
        let handle = open_raw_handle(path, false, true)?;
        let (size_bytes, geom_bps) = match query_disk_geometry(handle) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(e);
            }
        };
        let (logical_sector_size, physical_sector_size) =
            query_alignment_descriptor(handle, geom_bps);
        Ok(Self {
            handle,
            io_lock: Mutex::new(()),
            size_bytes,
            logical_sector_size,
            physical_sector_size,
            writable: false,
            _locked_volumes: None,
        })
    }

    /// 以唯讀 Direct I/O 開啟磁碟區或 VSS 快照裝置路徑（不呼叫 `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`）。
    pub fn open_readonly_volume(
        path: &str,
        size_bytes: u64,
        logical_sector_size: u32,
        physical_sector_size: u32,
    ) -> Result<Self, CloneError> {
        let handle = open_raw_handle(path, false, true)?;
        Ok(Self {
            handle,
            io_lock: Mutex::new(()),
            size_bytes,
            logical_sector_size: logical_sector_size.max(512),
            physical_sector_size: physical_sector_size.max(512),
            writable: false,
            _locked_volumes: None,
        })
    }

    /// 以可寫 Direct I/O 開啟目標實體磁碟，並自動鎖定與卸載該磁碟上所有掛載磁碟區。
    pub fn open_readwrite_locked(path: &str, disk_number: Option<u32>) -> Result<Self, CloneError> {
        let locked_volumes = if let Some(num) = disk_number {
            Some(LockedVolumeGuard::lock_and_dismount_disk(num)?)
        } else {
            None
        };
        let handle = open_raw_handle(path, true, true)?;
        let (size_bytes, geom_bps) = match query_disk_geometry(handle) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(e);
            }
        };
        let (logical_sector_size, physical_sector_size) =
            query_alignment_descriptor(handle, geom_bps);
        Ok(Self {
            handle,
            io_lock: Mutex::new(()),
            size_bytes,
            logical_sector_size,
            physical_sector_size,
            writable: true,
            _locked_volumes: locked_volumes,
        })
    }

    /// 通知 Windows 重新讀取該磁碟之分割表配置。
    pub fn refresh_partition_table(&self) {
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_DISK_UPDATE_PROPERTIES,
                null(),
                0,
                null_mut(),
                0,
                &mut ret,
                null_mut(),
            );
        }
    }

    fn read_raw_aligned(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut new_pos = 0i64;
        let seek_ok =
            unsafe { SetFilePointerEx(self.handle, offset as i64, &mut new_pos, FILE_BEGIN) };
        if seek_ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(CloneError::io(
                format!("定位讀取偏移 {}", offset),
                io::Error::from_raw_os_error(code as i32),
            ));
        }
        let mut bytes_read = 0u32;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_read,
                null_mut(),
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(CloneError::io(
                format!("Raw 讀取偏移 {}", offset),
                io::Error::from_raw_os_error(code as i32),
            ));
        }
        Ok(bytes_read as usize)
    }

    fn write_raw_aligned(&self, offset: u64, buf: &[u8]) -> Result<usize, CloneError> {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut new_pos = 0i64;
        let seek_ok =
            unsafe { SetFilePointerEx(self.handle, offset as i64, &mut new_pos, FILE_BEGIN) };
        if seek_ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(CloneError::io(
                format!("定位寫入偏移 {}", offset),
                io::Error::from_raw_os_error(code as i32),
            ));
        }
        let mut bytes_written = 0u32;
        let ok = unsafe {
            WriteFile(
                self.handle,
                buf.as_ptr(),
                buf.len() as u32,
                &mut bytes_written,
                null_mut(),
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(CloneError::io(
                format!("Raw 寫入偏移 {}", offset),
                io::Error::from_raw_os_error(code as i32),
            ));
        }
        Ok(bytes_written as usize)
    }
}

impl Drop for WindowsRawDisk {
    fn drop(&mut self) {
        if self.writable {
            self.refresh_partition_table();
        }
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

impl BlockDevice for WindowsRawDisk {
    fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    fn logical_sector_size(&self) -> u32 {
        self.logical_sector_size
    }

    fn physical_sector_size(&self) -> u32 {
        self.physical_sector_size
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError> {
        if offset >= self.size_bytes || buf.is_empty() {
            return Ok(0);
        }
        let align = self.logical_sector_size.max(512) as usize;
        let ptr_aligned = (buf.as_ptr() as usize).is_multiple_of(align);
        let off_aligned = offset.is_multiple_of(align as u64);
        let len_aligned = buf.len().is_multiple_of(align);

        if ptr_aligned && off_aligned && len_aligned {
            return self.read_raw_aligned(offset, buf);
        }

        // 若呼叫端緩衝區或偏移未對齊磁區（例如 MBR/GPT 探測使用 Vec），改走對齊暫存緩衝區
        let align_u64 = align as u64;
        let start_aligned = (offset / align_u64) * align_u64;
        let lead = (offset - start_aligned) as usize;
        let end = offset.saturating_add(buf.len() as u64).min(self.size_bytes);
        if end <= offset {
            return Ok(0);
        }
        let want = (end - offset) as usize;
        let total_span = lead + want;
        let aligned_len = total_span.div_ceil(align) * align;
        let mut scratch = crate::engine::AlignedBuffer::new(aligned_len);
        let n = self.read_raw_aligned(start_aligned, &mut scratch[..aligned_len])?;
        if n <= lead {
            return Ok(0);
        }
        let copy_len = (n - lead).min(want);
        buf[..copy_len].copy_from_slice(&scratch[lead..lead + copy_len]);
        Ok(copy_len)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize, CloneError> {
        if !self.writable {
            return Err(CloneError::SafetyBlocked(
                "目標實體磁碟以唯讀模式開啟，禁止寫入。".to_string(),
            ));
        }
        if offset >= self.size_bytes || buf.is_empty() {
            return Ok(0);
        }
        let align = self.logical_sector_size.max(512) as usize;
        let ptr_aligned = (buf.as_ptr() as usize).is_multiple_of(align);
        let off_aligned = offset.is_multiple_of(align as u64);
        let len_aligned = buf.len().is_multiple_of(align);

        if ptr_aligned && off_aligned && len_aligned {
            return self.write_raw_aligned(offset, buf);
        }

        let align_u64 = align as u64;
        let start_aligned = (offset / align_u64) * align_u64;
        let lead = (offset - start_aligned) as usize;
        let total_span = lead + buf.len();
        let aligned_len = total_span.div_ceil(align) * align;
        let mut scratch = crate::engine::AlignedBuffer::new(aligned_len);
        if lead != 0 || total_span != aligned_len {
            let _ = self.read_raw_aligned(start_aligned, &mut scratch[..aligned_len])?;
        }
        scratch[lead..lead + buf.len()].copy_from_slice(buf);
        self.write_raw_aligned(start_aligned, &scratch[..aligned_len])?;
        Ok(buf.len())
    }

    fn flush(&self) -> Result<(), CloneError> {
        let ok = unsafe { FlushFileBuffers(self.handle) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(CloneError::io(
                "刷新實體磁碟快取",
                io::Error::from_raw_os_error(code as i32),
            ));
        }
        Ok(())
    }
}

/// 掃描本機所有可存取的 Windows 實體磁碟（`PhysicalDrive0..31`）。
pub fn enumerate_physical_disks() -> Vec<DiskInfo> {
    let sys_disk = detect_system_disk_number();
    let mut disks = Vec::new();

    for idx in 0..MAX_PHYSICAL_DRIVES {
        let path = format!(r"\\.\PhysicalDrive{}", idx);
        let handle = match open_raw_handle(&path, false, true) {
            Ok(h) => h,
            Err(_) => continue,
        };

        let geom = query_disk_geometry(handle);
        let (size_bytes, geom_bps) = match geom {
            Ok(v) if v.0 > 0 => v,
            _ => {
                unsafe {
                    CloseHandle(handle);
                }
                continue;
            }
        };

        let (model, serial, bus_type, is_removable) = query_device_descriptor(handle);
        let (logical_sector_size, physical_sector_size) =
            query_alignment_descriptor(handle, geom_bps);
        let smart_health = query_smart_health(handle);

        let dev = WindowsRawDisk {
            handle,
            io_lock: Mutex::new(()),
            size_bytes,
            logical_sector_size,
            physical_sector_size,
            writable: false,
            _locked_volumes: None,
        };
        let partition_table = analyze_partition_table(&dev).unwrap_or_else(|e| {
            crate::partition::PartitionTableInfo {
                style: crate::partition::PartitionStyle::Uninitialized,
                disk_signature_or_guid: String::new(),
                partitions: Vec::new(),
                warnings: vec![format!("無法讀取分割表：{}", e)],
                unallocated_regions: Vec::new(),
            }
        });
        // dev Drop 會自動 CloseHandle(handle)

        disks.push(DiskInfo {
            index: idx,
            device_path: path,
            model,
            serial,
            bus_type,
            size_bytes,
            logical_sector_size,
            physical_sector_size,
            is_removable,
            is_system_disk: sys_disk == Some(idx),
            is_readonly: false,
            smart_health,
            partition_table,
        });
    }

    disks
}
