//! Windows 原生 NTFS 線上擴容/縮容（`FSCTL_EXTEND_VOLUME` / `FSCTL_SHRINK_VOLUME`）與
//! 克隆後 UEFI/MBR 開機引導修復（`bcdboot.exe`）。

use crate::disk::windows_disk::WindowsRawDisk;
use crate::error::CloneError;
use crate::fs::windows_format::find_volume_guid_for_partition;
use crate::partition::{analyze_partition_table, PartitionCategory, PartitionStyle};
use crate::text_zhtw::to_utf16_null;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    ShrinkAbort, ShrinkCommit, ShrinkPrepare, FSCTL_EXTEND_VOLUME, FSCTL_SHRINK_VOLUME,
    SHRINK_VOLUME_INFORMATION,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wait_for_volume_guid(disk_num: u32, start_bytes: u64) -> Option<String> {
    let drive_path = format!(r"\\.\PhysicalDrive{}", disk_num);
    if let Ok(ro) = WindowsRawDisk::open_readonly(&drive_path) {
        ro.refresh_partition_table();
    }
    for _ in 0..10 {
        if let Some(v) = find_volume_guid_for_partition(disk_num, start_bytes) {
            return Some(v);
        }
        thread::sleep(Duration::from_millis(400));
    }
    None
}

fn open_volume_rw(vol_guid: &str) -> Result<windows_sys::Win32::Foundation::HANDLE, CloneError> {
    let trimmed = vol_guid.trim_end_matches('\\');
    let wide = to_utf16_null(trimmed);
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        Err(CloneError::io(
            format!("開啟磁碟區 {} 失敗", trimmed),
            std::io::Error::last_os_error(),
        ))
    } else {
        Ok(h)
    }
}

/// 呼叫 Windows 原生 `FSCTL_EXTEND_VOLUME` 將克隆後的 NTFS 磁碟區擴展至指定磁區數。
pub fn extend_ntfs_volume_windows(
    disk_num: u32,
    part_start_bytes: u64,
    new_sector_count: u64,
) -> Result<String, CloneError> {
    let vol_guid = wait_for_volume_guid(disk_num, part_start_bytes).ok_or_else(|| {
        CloneError::Unsupported(
            "找不到對應之 Windows Volume GUID（請稍候於磁碟管理執行延伸或重新整理磁碟）。"
                .to_string(),
        )
    })?;

    let h = open_volume_rw(&vol_guid)?;
    let sectors_i64 = new_sector_count as i64;
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            FSCTL_EXTEND_VOLUME,
            &sectors_i64 as *const i64 as *const _,
            std::mem::size_of::<i64>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    let last_err = std::io::Error::last_os_error();
    unsafe {
        CloseHandle(h);
    }

    if ok != 0 {
        Ok(format!(
            "已透過 FSCTL_EXTEND_VOLUME 成功擴展 NTFS 磁碟區至 {} 磁區。",
            new_sector_count
        ))
    } else {
        Err(CloneError::io(
            "FSCTL_EXTEND_VOLUME 擴展 NTFS 失敗",
            last_err,
        ))
    }
}

/// 呼叫 Windows 原生 `FSCTL_SHRINK_VOLUME`（Prepare → Commit）將指定 NTFS 磁碟區預先縮容。
pub fn shrink_ntfs_volume_windows(
    disk_num: u32,
    part_start_bytes: u64,
    target_bytes: u64,
) -> Result<String, CloneError> {
    use crate::disk::BlockDevice;
    let drive_path = format!(r"\\.\PhysicalDrive{}", disk_num);
    let lss = WindowsRawDisk::open_readonly(&drive_path)
        .map(|d| d.logical_sector_size().max(512) as u64)
        .unwrap_or(512);
    let vol_guid = wait_for_volume_guid(disk_num, part_start_bytes).ok_or_else(|| {
        CloneError::Unsupported("找不到對應之 Windows Volume GUID，無法執行縮容。".to_string())
    })?;
    let h = open_volume_rw(&vol_guid)?;
    let mut info = SHRINK_VOLUME_INFORMATION {
        ShrinkRequestType: ShrinkPrepare,
        Flags: 0,
        NewNumberOfSectors: (target_bytes / lss) as i64,
    };
    let mut returned = 0u32;
    let prep = unsafe {
        DeviceIoControl(
            h,
            FSCTL_SHRINK_VOLUME,
            &info as *const _ as *const _,
            std::mem::size_of::<SHRINK_VOLUME_INFORMATION>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if prep == 0 {
        let err = std::io::Error::last_os_error();
        unsafe {
            CloseHandle(h);
        }
        return Err(CloneError::io(
            "FSCTL_SHRINK_VOLUME (Prepare) 失敗（可能有不可搬移之尾端系統檔，建議先執行 diskpart shrink）",
            err,
        ));
    }

    // 依 Microsoft 文件：ShrinkCommit / ShrinkAbort 應將 NewNumberOfSectors 設為 0
    info.ShrinkRequestType = ShrinkCommit;
    info.NewNumberOfSectors = 0;
    let commit = unsafe {
        DeviceIoControl(
            h,
            FSCTL_SHRINK_VOLUME,
            &info as *const _ as *const _,
            std::mem::size_of::<SHRINK_VOLUME_INFORMATION>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    let commit_err = std::io::Error::last_os_error();
    if commit == 0 {
        info.ShrinkRequestType = ShrinkAbort;
        info.NewNumberOfSectors = 0;
        unsafe {
            DeviceIoControl(
                h,
                FSCTL_SHRINK_VOLUME,
                &info as *const _ as *const _,
                std::mem::size_of::<SHRINK_VOLUME_INFORMATION>() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            );
            CloseHandle(h);
        }
        return Err(CloneError::io(
            "FSCTL_SHRINK_VOLUME (Commit) 失敗",
            commit_err,
        ));
    }

    unsafe {
        CloseHandle(h);
    }
    Ok(format!(
        "已透過 FSCTL_SHRINK_VOLUME 預先縮容 NTFS 磁碟區至約 {} MiB。",
        target_bytes / (1024 * 1024)
    ))
}

struct TempDriveMount {
    letter: String,
    active: bool,
}

impl TempDriveMount {
    fn mount(vol_guid: &str, letter: &str) -> Result<Self, CloneError> {
        let out = Command::new("mountvol.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args([letter, vol_guid])
            .output()
            .map_err(|e| CloneError::io("執行 mountvol 掛載暫時磁碟機代號", e))?;
        if !out.status.success() {
            return Err(CloneError::IoError {
                context: format!(
                    "mountvol 掛載 {} → {} 失敗：{}",
                    letter,
                    vol_guid,
                    String::from_utf8_lossy(&out.stdout).trim()
                ),
                source: std::io::Error::other("mountvol non-zero"),
            });
        }
        Ok(Self {
            letter: letter.to_string(),
            active: true,
        })
    }
}

impl Drop for TempDriveMount {
    fn drop(&mut self) {
        if self.active {
            let _ = Command::new("mountvol.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args([&self.letter, "/D"])
                .output();
            self.active = false;
        }
    }
}

fn find_free_drive_letter(skip: &[char]) -> Option<String> {
    for c in ('G'..='Z').rev() {
        if skip.contains(&c) {
            continue;
        }
        let path = format!(r"{}:\", c);
        if !Path::new(&path).exists() {
            return Some(format!("{}:", c));
        }
    }
    None
}

/// 自動為指定目標磁碟偵測 Windows 系統分割區與 ESP/開機區，暫時掛載代號並執行 `bcdboot.exe` 重建開機引導。
pub fn repair_cloned_disk_boot_windows(disk_num: u32) -> Result<String, CloneError> {
    let drive_path = format!(r"\\.\PhysicalDrive{}", disk_num);
    let dev = WindowsRawDisk::open_readonly(&drive_path)?;
    dev.refresh_partition_table();
    let table = analyze_partition_table(&dev)?;
    drop(dev);

    if matches!(table.style, PartitionStyle::Uninitialized) {
        return Err(CloneError::PartitionTableError(
            "目標磁碟尚未初始化，無法修復開機引導。".to_string(),
        ));
    }

    let mut mounts: Vec<TempDriveMount> = Vec::new();
    let mut used_letters: Vec<char> = Vec::new();

    // 找出包含 \Windows\System32\winload.efi 或 winload.exe 的 Windows 系統分割區
    let mut windows_dir: Option<String> = None;
    let mut win_part_start: Option<u64> = None;
    let mut boot_letter: Option<String> = None;
    let mut boot_part_start: Option<u64> = None;

    for p in &table.partitions {
        if matches!(p.category, PartitionCategory::Efi)
            || (!matches!(p.category, PartitionCategory::WindowsData)
                && boot_part_start.is_none()
                && p.bootable)
        {
            boot_part_start = Some(p.start_bytes);
        }
    }

    // 暫時檢查每個分割區尋找 Windows 目錄
    for p in &table.partitions {
        if !matches!(p.category, PartitionCategory::WindowsData) {
            continue;
        }
        let Some(vol_guid) = wait_for_volume_guid(disk_num, p.start_bytes) else {
            continue;
        };
        let Some(letter) = find_free_drive_letter(&used_letters) else {
            continue;
        };
        if let Some(ch) = letter.chars().next() {
            used_letters.push(ch);
        }
        let Ok(m) = TempDriveMount::mount(&vol_guid, &letter) else {
            continue;
        };
        let efi_loader = format!(r"{}\Windows\System32\winload.efi", letter);
        let bios_loader = format!(r"{}\Windows\System32\winload.exe", letter);
        if fs::metadata(&efi_loader).is_ok() || fs::metadata(&bios_loader).is_ok() {
            windows_dir = Some(format!(r"{}\Windows", letter));
            win_part_start = Some(p.start_bytes);
            if matches!(table.style, PartitionStyle::Mbr) && boot_part_start.is_none() {
                boot_part_start = Some(p.start_bytes);
            }
            mounts.push(m);
            break;
        }
        drop(m);
    }

    let win_dir = windows_dir.ok_or_else(|| {
        CloneError::Unsupported(
            "在目標磁碟的分割區中找不到 Windows\\System32\\winload.efi / winload.exe，無法自動重建開機引導。"
                .to_string(),
        )
    })?;

    // 掛載 ESP 或 MBR 獨立 Active 開機分割區
    let target_boot_start = boot_part_start.ok_or_else(|| {
        CloneError::Unsupported(
            "找不到目標磁碟的 EFI 系統分割區 (ESP) 或 Active 開機分割區。".to_string(),
        )
    })?;

    let need_separate_boot_mount =
        matches!(table.style, PartitionStyle::Gpt) || Some(target_boot_start) != win_part_start;
    if need_separate_boot_mount {
        let vol_guid = wait_for_volume_guid(disk_num, target_boot_start).ok_or_else(|| {
            CloneError::Unsupported(
                "找不到開機引導分割區 (ESP/System Reserved) 對應之 Volume GUID，請稍候再試。"
                    .to_string(),
            )
        })?;
        let letter = find_free_drive_letter(&used_letters).ok_or_else(|| {
            CloneError::Unsupported("系統已無可用磁碟機代號可供暫時掛載開機分割區。".to_string())
        })?;
        let m = TempDriveMount::mount(&vol_guid, &letter)?;
        boot_letter = Some(letter);
        mounts.push(m);
    }

    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let bcdboot = format!(r"{}\System32\bcdboot.exe", sys_root.trim_end_matches('\\'));

    let mut args = vec![win_dir.clone()];
    let firmware_flag = if matches!(table.style, PartitionStyle::Gpt) {
        "UEFI"
    } else {
        "BIOS"
    };
    let s_drv = boot_letter.unwrap_or_else(|| win_dir.trim_end_matches(r"\Windows").to_string());
    args.push("/s".to_string());
    args.push(s_drv);
    args.push("/f".to_string());
    args.push(firmware_flag.to_string());

    let out = Command::new(&bcdboot)
        .creation_flags(CREATE_NO_WINDOW)
        .args(&args)
        .output()
        .map_err(|e| CloneError::io("執行 bcdboot.exe 重建開機引導", e))?;

    // RAII 自動卸載暫時磁碟機代號
    drop(mounts);

    if out.status.success() {
        Ok(format!(
            "已透過 bcdboot.exe ({}) 成功重建磁碟 #{} 開機引導！\n{}",
            firmware_flag,
            disk_num,
            String::from_utf8_lossy(&out.stdout).trim()
        ))
    } else {
        Err(CloneError::IoError {
            context: format!(
                "bcdboot.exe ({}) 失敗（exit={:?}）：{}",
                firmware_flag,
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).trim()
            ),
            source: std::io::Error::other("bcdboot non-zero"),
        })
    }
}
