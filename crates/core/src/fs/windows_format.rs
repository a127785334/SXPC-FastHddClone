//! Windows 原生分割區格式化整合（NTFS / exFAT 呼叫 `fmifs.dll!FormatEx`，FAT32 走自研突破 32GB 引擎）與 UEFI `bcdboot` 修復。

use super::fat32::{format_fat32, Fat32FormatOptions};
use crate::disk::windows_disk::WindowsRawDisk;
use crate::error::CloneError;
use crate::text_zhtw::{from_utf16_trimmed, to_utf16_null};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FILE_SHARE_READ,
    FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::IO::DeviceIoControl;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows 支援之格式化檔案系統。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsFormatFs {
    Ntfs,
    ExFat,
    Fat32,
}

impl WindowsFormatFs {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Ntfs => "NTFS",
            Self::ExFat => "exFAT",
            Self::Fat32 => "FAT32 (突破 32GB 上限)",
        }
    }

    fn fmifs_name(&self) -> &'static str {
        match self {
            Self::Ntfs => "NTFS",
            Self::ExFat => "exFAT",
            Self::Fat32 => "FAT32",
        }
    }
}

/// 依據 `(磁碟編號, 起始位元組偏移)` 查詢 Windows 暴露之 `\\?\Volume{GUID}\` 路徑（免磁碟代號亦適用 WinPE）。
pub fn find_volume_guid_for_partition(disk_num: u32, start_bytes: u64) -> Option<String> {
    let mut vol_name = [0u16; 260];
    let find = unsafe { FindFirstVolumeW(vol_name.as_mut_ptr(), vol_name.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut found = None;
    loop {
        let raw_name = from_utf16_trimmed(&vol_name);
        let trimmed = raw_name.trim_end_matches('\\');
        if !trimmed.is_empty() {
            let wide = to_utf16_null(trimmed);
            let vh = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                )
            };
            if vh != INVALID_HANDLE_VALUE {
                let mut buf = vec![0u8; 4096];
                let mut ret = 0u32;
                let ok = unsafe {
                    DeviceIoControl(
                        vh,
                        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                        null(),
                        0,
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        &mut ret,
                        null_mut(),
                    )
                };
                unsafe {
                    CloseHandle(vh);
                }
                if ok != 0 && ret >= 32 {
                    let count = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                    for i in 0..count {
                        let off = 8 + i * 24;
                        if off + 16 > buf.len() {
                            break;
                        }
                        let dno = u32::from_le_bytes([
                            buf[off],
                            buf[off + 1],
                            buf[off + 2],
                            buf[off + 3],
                        ]);
                        let ext_start =
                            i64::from_le_bytes(buf[off + 8..off + 16].try_into().unwrap()) as u64;
                        if dno == disk_num && ext_start == start_bytes {
                            found = Some(format!("{}\\", trimmed));
                            break;
                        }
                    }
                }
            }
        }

        if found.is_some() {
            break;
        }
        let next = unsafe { FindNextVolumeW(find, vol_name.as_mut_ptr(), vol_name.len() as u32) };
        if next == 0 {
            break;
        }
    }

    unsafe {
        FindVolumeClose(find);
    }
    found
}

static FORMAT_EX_OK: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn format_ex_callback(
    command: u32,
    _sub_action: u32,
    action_info: *mut c_void,
) -> u8 {
    // CALLBACKCOMMAND::DONE == 11 (0x0B), action_info points to BOOLEAN (1 = success)
    if command == 11 && !action_info.is_null() {
        let ok = *(action_info as *const u8) != 0;
        FORMAT_EX_OK.store(ok, Ordering::Relaxed);
    }
    1 // TRUE = continue
}

fn call_fmifs_format_ex(
    volume_root: &str,
    fs: WindowsFormatFs,
    label: &str,
    cluster_size: u32,
) -> Result<(), CloneError> {
    type FormatExFn = unsafe extern "system" fn(
        drive_root: *const u16,
        media_flag: u32,
        fs_type: *const u16,
        label: *const u16,
        quick_format: i32,
        cluster_size: u32,
        callback: unsafe extern "system" fn(u32, u32, *mut c_void) -> u8,
    );

    unsafe {
        let dll = to_utf16_null("fmifs.dll");
        let mut hmod = GetModuleHandleW(dll.as_ptr());
        if hmod.is_null() {
            hmod = LoadLibraryW(dll.as_ptr());
        }
        if hmod.is_null() {
            return Err(CloneError::Unsupported("系統缺少 fmifs.dll".to_string()));
        }
        let Some(proc) = GetProcAddress(hmod, c"FormatEx".as_ptr() as *const u8) else {
            return Err(CloneError::Unsupported(
                "fmifs.dll 未匯出 FormatEx".to_string(),
            ));
        };
        let func: FormatExFn = std::mem::transmute(proc);
        FORMAT_EX_OK.store(false, Ordering::Relaxed);
        let root_w = to_utf16_null(volume_root);
        let fs_w = to_utf16_null(fs.fmifs_name());
        let label_w = to_utf16_null(label);
        // FMIFS_HARDDISK == 0x0C
        func(
            root_w.as_ptr(),
            0x0C,
            fs_w.as_ptr(),
            label_w.as_ptr(),
            1,
            cluster_size,
            format_ex_callback,
        );
    }

    if FORMAT_EX_OK.load(Ordering::Relaxed) {
        Ok(())
    } else {
        Err(CloneError::IoError {
            context: format!("fmifs.dll!FormatEx 格式化 {} 失敗", fs.fmifs_name()),
            source: std::io::Error::other("FormatEx callback 回報失敗"),
        })
    }
}

fn call_format_com_fallback(
    volume_root: &str,
    fs: WindowsFormatFs,
    label: &str,
    cluster_size: u32,
) -> Result<(), CloneError> {
    let target = volume_root.trim_end_matches('\\');
    let mut cmd = Command::new("format.com");
    cmd.creation_flags(CREATE_NO_WINDOW)
        .arg(target)
        .arg(format!("/FS:{}", fs.fmifs_name()))
        .arg("/Q")
        .arg("/Y")
        .arg(format!("/A:{}", cluster_size.max(512)));
    if !label.trim().is_empty() {
        cmd.arg(format!("/V:{}", label.trim()));
    }
    let out = cmd
        .output()
        .map_err(|e| CloneError::io("執行 format.com 格式化", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(CloneError::IoError {
            context: format!(
                "format.com 失敗（exit={:?}）：{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ),
            source: std::io::Error::other("format.com 非零退出"),
        })
    }
}

/// 格式化 Windows 實體磁碟上指定偏移的分割區。
pub fn format_partition_windows(
    disk_num: u32,
    start_bytes: u64,
    size_bytes: u64,
    fs: WindowsFormatFs,
    label: &str,
    cluster_size: u32,
) -> Result<String, CloneError> {
    let drive_path = format!(r"\\.\PhysicalDrive{}", disk_num);

    if matches!(fs, WindowsFormatFs::Fat32) {
        let dev = WindowsRawDisk::open_readwrite_locked(&drive_path, Some(disk_num))?;
        let opts = Fat32FormatOptions {
            volume_label: label.to_string(),
            cluster_size_bytes: (cluster_size > 0).then_some(cluster_size),
        };
        let rep = format_fat32(&dev, start_bytes, size_bytes, &opts)?;
        dev.refresh_partition_table();
        let warn = if rep.label_was_sanitized {
            "\n※ FAT32 卷標僅支援最多 11 碼大寫英數，已自動調整。"
        } else {
            ""
        };
        return Ok(format!(
            "FAT32 格式化完成！\n叢集大小：{} B | 總叢集數：{}\n資料區 4K 對齊：{} | 卷標：{}{}",
            rep.layout.cluster_size_bytes,
            rep.layout.total_clusters,
            if rep.layout.data_is_4k_aligned {
                "是 ✓"
            } else {
                "否"
            },
            rep.volume_label_ascii,
            warn
        ));
    }

    // NTFS / exFAT：先刷新分割表並等待 Windows 掛載出 Volume GUID（最長 4 秒）
    if let Ok(ro) = WindowsRawDisk::open_readonly(&drive_path) {
        ro.refresh_partition_table();
    }
    let mut vol_opt = None;
    for _ in 0..8 {
        if let Some(v) = find_volume_guid_for_partition(disk_num, start_bytes) {
            vol_opt = Some(v);
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }
    let vol_root = vol_opt.ok_or_else(|| CloneError::IoError {
        context: "Windows 尚未為新分割區指派 Volume GUID，請稍候再重試格式化。".to_string(),
        source: std::io::Error::other("找不到目標磁碟區"),
    })?;

    let cs = if cluster_size == 0 {
        4096
    } else {
        cluster_size
    };
    match call_fmifs_format_ex(&vol_root, fs, label, cs) {
        Ok(()) => Ok(format!(
            "{} 快速格式化完成！卷標：{}",
            fs.fmifs_name(),
            label
        )),
        Err(_) => {
            call_format_com_fallback(&vol_root, fs, label, cs)?;
            Ok(format!(
                "{} 快速格式化完成（透過 format.com）！卷標：{}",
                fs.fmifs_name(),
                label
            ))
        }
    }
}

/// 呼叫系統內建 `bcdboot.exe` 為轉換成 GPT 的 Windows 系統碟重建 UEFI (ESP) 引導檔。
pub fn repair_uefi_boot_bcdboot(windows_dir: &str, esp_drive: &str) -> Result<String, CloneError> {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let bcdboot = format!(r"{}\System32\bcdboot.exe", sys_root.trim_end_matches('\\'));
    let out = Command::new(&bcdboot)
        .creation_flags(CREATE_NO_WINDOW)
        .args([windows_dir, "/s", esp_drive, "/f", "UEFI"])
        .output()
        .map_err(|e| CloneError::io("執行 bcdboot.exe 重建 UEFI 引導", e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(CloneError::IoError {
            context: format!(
                "bcdboot.exe 失敗（exit={:?}）：{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout)
            ),
            source: std::io::Error::other("bcdboot 非零退出"),
        })
    }
}
