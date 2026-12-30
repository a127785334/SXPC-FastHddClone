//! M4 Windows VSS（Volume Shadow Copy Service）不重開機熱克隆來源封裝。
//!
//! 設計重點：
//! - 零新增靜態 DLL 依賴（透過 Windows 內建 CIM/PowerShell `Win32_ShadowCopy` 建立與回收快照），
//!   完全不影響 WinPE 精簡環境載入執行檔。
//! - `VssHotSourceDevice` 欄位順序嚴格確保 `overlay`（持有所有快照裝置控制代碼）
//!   於 `_cleanup`（刪除 VSS 快照）**之前**釋放。

use serde::{Deserialize, Serialize};

/// 單一已建立之 VSS 磁碟區快照摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VssSnapshotEntry {
    pub volume_guid: String,
    pub shadow_id: String,
    pub device_object: String,
    pub disk_start_bytes: u64,
    pub length_bytes: u64,
}

/// 整顆磁碟開啟 VSS 熱克隆會話後之狀態摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VssSessionSummary {
    pub disk_number: u32,
    pub snapshots: Vec<VssSnapshotEntry>,
    pub skipped_notes: Vec<String>,
}

#[cfg(windows)]
mod win_impl {
    use super::{VssSessionSummary, VssSnapshotEntry};
    use crate::disk::overlay_device::{OverlayBlockDevice, VolumeOverlayExtent};
    use crate::disk::windows_disk::{is_winpe_environment, WindowsRawDisk};
    use crate::disk::BlockDevice;
    use crate::error::CloneError;
    use crate::fs::{detect_fs_kind, FsDetectedKind};
    use crate::text_zhtw::{from_utf16_trimmed, to_utf16_null};
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FILE_SHARE_READ,
        FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    struct VssShadowCleanup {
        shadow_ids: Vec<String>,
    }

    impl Drop for VssShadowCleanup {
        fn drop(&mut self) {
            for id in self.shadow_ids.drain(..) {
                let _ = Command::new("powershell.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .env("SXPC_VSS_ID", &id)
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "Get-CimInstance -ClassName Win32_ShadowCopy | Where-Object { $_.ID -eq $env:SXPC_VSS_ID } | Remove-CimInstance -ErrorAction SilentlyContinue",
                    ])
                    .output();
            }
        }
    }

    fn enumerate_disk_volumes(disk_num: u32) -> Vec<(u64, u64, String)> {
        let mut out = Vec::new();
        let mut vol_name = [0u16; 260];
        let find = unsafe { FindFirstVolumeW(vol_name.as_mut_ptr(), vol_name.len() as u32) };
        if find == INVALID_HANDLE_VALUE {
            return out;
        }
        loop {
            let raw = from_utf16_trimmed(&vol_name);
            let trimmed = raw.trim_end_matches('\\');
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
                        // 僅對單一連續區段之基本磁碟區建立 VSS 疊加（動態跨碟區由底層讀回）
                        if count == 1 {
                            let dno = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                            let ext_start =
                                i64::from_le_bytes(buf[16..24].try_into().unwrap()) as u64;
                            let ext_len =
                                i64::from_le_bytes(buf[24..32].try_into().unwrap()) as u64;
                            if dno == disk_num && ext_len > 0 {
                                out.push((ext_start, ext_len, format!("{}\\", trimmed)));
                            }
                        }
                    }
                }
            }
            if unsafe { FindNextVolumeW(find, vol_name.as_mut_ptr(), vol_name.len() as u32) } == 0 {
                break;
            }
        }
        unsafe {
            FindVolumeClose(find);
        }
        out.sort_by_key(|&(s, _, _)| s);
        out
    }

    enum SnapshotCreateOutcome {
        Created(String, String),
        SkippedUnmounted(String),
    }

    fn create_vss_snapshot(vol_guid: &str) -> Result<SnapshotCreateOutcome, CloneError> {
        let script = r#"
$v = Get-CimInstance -ClassName Win32_Volume | Where-Object { $_.DeviceID -eq $env:SXPC_VSS_VOL } | Select-Object -First 1
$hasLetter = ($null -ne $v -and -not [string]::IsNullOrEmpty($v.DriveLetter))
$target = if ($hasLetter) { "$($v.DriveLetter)\" } else { $env:SXPC_VSS_VOL }
$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{ Volume = $target; Context = 'ClientAccessible' }
if ($r.ReturnValue -ne 0) {
    if (-not $hasLetter) {
        Write-Output "SKIP_UNMOUNTED=ReturnValue $($r.ReturnValue)（目標：$target）"
        exit 0
    }
    Write-Error "Win32_ShadowCopy.Create 回傳錯誤碼 $($r.ReturnValue)（目標：$target）"
    exit 1
}
$s = Get-CimInstance -ClassName Win32_ShadowCopy | Where-Object { $_.ID -eq $r.ShadowID } | Select-Object -First 1
if (-not $s -or -not $s.DeviceObject) {
    Write-Error "找不到已建立之 VSS 快照物件 $($r.ShadowID)"
    exit 2
}
Write-Output "SHADOW_ID=$($r.ShadowID)"
Write-Output "DEVICE_OBJECT=$($s.DeviceObject)"
"#;
        let out = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .env("SXPC_VSS_VOL", vol_guid)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .map_err(|e| CloneError::io("執行 PowerShell 建立 VSS 卷影快照", e))?;

        if !out.status.success() {
            return Err(CloneError::Unsupported(format!(
                "建立 VSS 快照失敗（{}）：{}",
                vol_guid,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut shadow_id = None;
        let mut dev_obj = None;
        for line in stdout.lines() {
            let trimmed = line.trim();
            if let Some(reason) = trimmed.strip_prefix("SKIP_UNMOUNTED=") {
                return Ok(SnapshotCreateOutcome::SkippedUnmounted(
                    reason.trim().to_string(),
                ));
            }
            if let Some(v) = trimmed.strip_prefix("SHADOW_ID=") {
                shadow_id = Some(v.trim().to_string());
            } else if let Some(v) = trimmed.strip_prefix("DEVICE_OBJECT=") {
                dev_obj = Some(v.trim().to_string());
            }
        }
        match (shadow_id, dev_obj) {
            (Some(id), Some(obj)) if !id.is_empty() && !obj.is_empty() => {
                Ok(SnapshotCreateOutcome::Created(id, obj))
            }
            _ => Err(CloneError::Unsupported(format!(
                "VSS 快照回應格式異常：{}",
                stdout.trim()
            ))),
        }
    }

    /// 持有 VSS 快照控制代碼之唯讀熱克隆來源裝置（Drop 時自動先關控制代碼再移除快照）。
    pub struct VssHotSourceDevice {
        overlay: OverlayBlockDevice,
        _cleanup: VssShadowCleanup,
        summary: VssSessionSummary,
    }

    impl VssHotSourceDevice {
        /// 為指定實體磁碟上的所有 NTFS 磁碟區建立凍結 VSS 快照並組成 `OverlayBlockDevice`。
        pub fn open_for_disk(disk_path: &str, disk_num: u32) -> Result<Self, CloneError> {
            if is_winpe_environment() {
                return Err(CloneError::Unsupported(
                    "您目前位於 WinPE 離線救援環境，磁碟已未鎖定系統檔，無需也不支援啟用 VSS 熱克隆；請取消勾選「VSS 熱克隆」後直接對烤。"
                        .to_string(),
                ));
            }

            let raw_disk = Arc::new(WindowsRawDisk::open_readonly(disk_path)?);
            let lss = raw_disk.logical_sector_size();
            let pss = raw_disk.physical_sector_size();

            let volumes = enumerate_disk_volumes(disk_num);
            let mut cleanup = VssShadowCleanup {
                shadow_ids: Vec::new(),
            };
            let mut overlays = Vec::new();
            let mut snapshots = Vec::new();
            let mut skipped_notes = Vec::new();

            for (start, len, vol_guid) in volumes {
                let fs_kind = detect_fs_kind(raw_disk.as_ref(), start);
                if fs_kind != FsDetectedKind::Ntfs {
                    skipped_notes.push(format!(
                        "偏移 {}B ({}) 非 NTFS，將直接由底層裝置讀取。",
                        start,
                        fs_kind.label_zh()
                    ));
                    continue;
                }

                let (shadow_id, dev_obj) = match create_vss_snapshot(&vol_guid)? {
                    SnapshotCreateOutcome::Created(id, obj) => (id, obj),
                    SnapshotCreateOutcome::SkippedUnmounted(reason) => {
                        skipped_notes.push(format!(
                            "未掛載 NTFS 磁碟區 {} 無法建立 VSS 快照（{}），將改由底層裝置直接讀取。",
                            vol_guid, reason
                        ));
                        continue;
                    }
                };
                // 立即放入 cleanup 守衛，確保後續若發生任何錯誤也會清理已建立之快照
                cleanup.shadow_ids.push(shadow_id.clone());

                let snap_path = dev_obj.trim_end_matches('\\');
                let snap_dev = WindowsRawDisk::open_readonly_volume(snap_path, len, lss, pss)?;
                overlays.push(VolumeOverlayExtent {
                    disk_start_bytes: start,
                    length_bytes: len,
                    device: Arc::new(snap_dev),
                    label: format!("VSS {}", vol_guid),
                });
                snapshots.push(VssSnapshotEntry {
                    volume_guid: vol_guid,
                    shadow_id,
                    device_object: dev_obj,
                    disk_start_bytes: start,
                    length_bytes: len,
                });
            }

            if snapshots.is_empty() {
                skipped_notes.push(
                    "此磁碟未偵測到可建立 VSS 快照之 NTFS 磁碟區，將使用底層裝置讀取。".to_string(),
                );
            }

            let overlay = OverlayBlockDevice::new(raw_disk, overlays)?;
            Ok(Self {
                overlay,
                _cleanup: cleanup,
                summary: VssSessionSummary {
                    disk_number: disk_num,
                    snapshots,
                    skipped_notes,
                },
            })
        }

        pub fn summary(&self) -> &VssSessionSummary {
            &self.summary
        }
    }

    impl BlockDevice for VssHotSourceDevice {
        fn size_bytes(&self) -> u64 {
            self.overlay.size_bytes()
        }

        fn logical_sector_size(&self) -> u32 {
            self.overlay.logical_sector_size()
        }

        fn physical_sector_size(&self) -> u32 {
            self.overlay.physical_sector_size()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError> {
            self.overlay.read_at(offset, buf)
        }

        fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize, CloneError> {
            self.overlay.write_at(offset, buf)
        }

        fn flush(&self) -> Result<(), CloneError> {
            self.overlay.flush()
        }
    }
}

#[cfg(windows)]
pub use win_impl::VssHotSourceDevice;
