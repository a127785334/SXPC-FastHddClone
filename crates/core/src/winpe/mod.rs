//! 繁體中文 WinPE 救援隨身碟 / ISO 製作與現有 PE 注入核心模組。
//!
//! 支援免安裝 Windows ADK（直接取用本機繁中 `Winre.wim` + 系統開機檔）製作 UEFI + Legacy BIOS
//! 雙開機隨身碟或開機 ISO，也支援非破壞性注入既有 WinPE（微PE `WEPE64.WIM`、標準 `boot.wim`）。

pub mod iso_builder;
#[cfg(windows)]
pub mod windows_builder;

use crate::error::CloneError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// WinPE 製作 / 注入器操作模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WinPeOperationMode {
    /// 製作 SXPC 繁中 WinPE UEFI + Legacy BIOS 雙開機隨身碟（會清除目標隨身碟）。
    CreateUsb,
    /// 製作 SXPC 繁中 WinPE UEFI + Legacy BIOS 雙開機 ISO 映像檔。
    CreateIso,
    /// 非破壞性注入既有 WinPE 隨身碟或 `boot.wim` / `WEPE64.WIM`。
    InjectExisting,
}

impl WinPeOperationMode {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::CreateUsb => "製作雙開機隨身碟 (UEFI + BIOS)",
            Self::CreateIso => "製作雙開機 ISO 映像檔",
            Self::InjectExisting => "注入既有 WinPE 隨身碟 / WIM",
        }
    }
}

/// 基底 WIM 映像來源選擇。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WinPeBaseSource {
    /// 自動偵測本機 `Winre.wim`（優先免裝 ADK）或 Windows ADK `winpe.wim`。
    AutoDetect,
    /// 使用者手動指定之 `.wim` 映像路徑。
    CustomWim(PathBuf),
}

/// 本機 WinPE 製作環境偵測結果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WinPeEnvironmentInfo {
    pub winre_wim_path: Option<PathBuf>,
    pub adk_winpe_wim_path: Option<PathBuf>,
    pub bootmgr_bios_path: Option<PathBuf>,
    pub bootmgfw_efi_path: Option<PathBuf>,
    pub etfsboot_path: Option<PathBuf>,
    pub boot_sdi_path: Option<PathBuf>,
    pub boot_fonts_dir: Option<PathBuf>,
    pub dism_available: bool,
    pub bcdedit_available: bool,
    pub bootsect_path: Option<PathBuf>,
    pub is_winpe: bool,
    pub notes: Vec<String>,
}

impl WinPeEnvironmentInfo {
    /// 是否具備免裝 ADK 製作可開機隨身碟或 ISO 所需的核心檔案與工具。
    pub fn can_build_standalone(&self) -> bool {
        (self.winre_wim_path.is_some() || self.adk_winpe_wim_path.is_some())
            && self.boot_sdi_path.is_some()
            && self.dism_available
            && self.bcdedit_available
            && (self.bootmgr_bios_path.is_some() || self.bootmgfw_efi_path.is_some())
    }
}

/// 可安全作為 WinPE 製作目標之 USB / 可移除式磁碟。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsbTargetDisk {
    pub disk_index: u32,
    pub device_path: String,
    pub model: String,
    pub size_bytes: u64,
    pub drive_letters: Vec<String>,
    pub is_removable: bool,
    /// 超過 128 GiB 時提示使用者避免誤格式化外接資料硬碟。
    pub large_disk_warning: bool,
}

/// WinPE 製作 / 注入作業參數。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WinPeBuildOptions {
    pub mode: WinPeOperationMode,
    pub base_source: WinPeBaseSource,
    pub target_usb_disk_index: Option<u32>,
    pub output_iso_path: Option<PathBuf>,
    pub existing_wim_or_drive: Option<PathBuf>,
    pub gui_exe_path: PathBuf,
    pub cli_exe_path: Option<PathBuf>,
    pub drivers_dir: Option<PathBuf>,
    pub auto_launch_gui: bool,
    pub keep_cmd_after_exit: bool,
    pub backup_existing_wim: bool,
    pub volume_label: String,
}

impl Default for WinPeBuildOptions {
    fn default() -> Self {
        Self {
            mode: WinPeOperationMode::CreateIso,
            base_source: WinPeBaseSource::AutoDetect,
            target_usb_disk_index: None,
            output_iso_path: None,
            existing_wim_or_drive: None,
            gui_exe_path: PathBuf::from("SXPC-FastHddClone.exe"),
            cli_exe_path: None,
            drivers_dir: None,
            auto_launch_gui: true,
            keep_cmd_after_exit: true,
            backup_existing_wim: true,
            volume_label: "SXPC_WINPE".to_string(),
        }
    }
}

/// 即時步驟進度回報。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WinPeProgress {
    pub step_index: u8,
    pub total_steps: u8,
    pub percent: f64,
    pub message: String,
}

/// WinPE 製作 / 注入完成報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WinPeBuildReport {
    pub mode: WinPeOperationMode,
    pub base_wim_used: String,
    pub output_target: String,
    pub drivers_injected: usize,
    pub backup_path: Option<PathBuf>,
    pub iso_size_bytes: Option<u64>,
    pub uefi_bootable: bool,
    pub bios_bootable: bool,
    pub elapsed_secs: f64,
    pub notes: Vec<String>,
}

/// 產生全新 SXPC WinPE 使用之 `winpeshl.ini`（取代 `Winre.wim` 預設的 `recenv.exe`）。
pub fn generate_fresh_winpeshl_ini(auto_launch: bool, keep_cmd: bool) -> String {
    if auto_launch {
        let flag = if keep_cmd { "/k" } else { "/c" };
        format!(
            "[LaunchApps]\r\n%SYSTEMDRIVE%\\Windows\\System32\\wpeinit.exe\r\n%SYSTEMDRIVE%\\Windows\\System32\\cmd.exe, {flag} %SYSTEMDRIVE%\\Windows\\System32\\SXPC\\sxpc_boot.cmd\r\n"
        )
    } else {
        "[LaunchApps]\r\n%SYSTEMDRIVE%\\Windows\\System32\\wpeinit.exe\r\n%SYSTEMDRIVE%\\Windows\\System32\\cmd.exe\r\n"
            .to_string()
    }
}

/// 產生全新 SXPC WinPE 開機引導批次檔 `sxpc_boot.cmd`。
pub fn generate_sxpc_boot_cmd(keep_cmd: bool) -> String {
    let launch = if keep_cmd {
        "start \"\" \"X:\\Windows\\System32\\SXPC\\SXPC-FastHddClone.exe\""
    } else {
        "start \"\" /wait \"X:\\Windows\\System32\\SXPC\\SXPC-FastHddClone.exe\""
    };
    format!(
        "@echo off\r\n\
         chcp 65001 >nul\r\n\
         echo.\r\n\
         echo ============================================================\r\n\
         echo   SXPC(三鈊電腦) FastHddClone (Zh-Tw) WinPE 救援環境\r\n\
         echo   提示：桌面亦已放置 SXPC-FastHddClone.cmd 捷徑可供重開程式\r\n\
         echo ============================================================\r\n\
         {launch}\r\n"
    )
}

/// 產生置於桌面與 System32 的快速啟動批次檔 `SXPC-FastHddClone.cmd`。
pub fn generate_desktop_launcher_cmd() -> String {
    "@echo off\r\nstart \"\" \"%SYSTEMDRIVE%\\Windows\\System32\\SXPC\\SXPC-FastHddClone.exe\"\r\n"
        .to_string()
}

/// 以非破壞性方式合併既有 WinPE 的 `winpeshl.ini`（保留微PE `PECMD.EXE` 等既有外殼）。
///
/// 回傳 `None` 代表不需覆寫原檔（未勾選自動啟動，或已包含 `SXPC-FastHddClone.exe`）。
pub fn merge_existing_winpeshl_ini(existing: Option<&str>, auto_launch: bool) -> Option<String> {
    if !auto_launch {
        return None;
    }
    let sxpc_line = "%SYSTEMDRIVE%\\Windows\\System32\\cmd.exe, /c start \"\" \"%SYSTEMDRIVE%\\Windows\\System32\\SXPC\\SXPC-FastHddClone.exe\"";
    let Some(raw) = existing else {
        return Some(generate_fresh_winpeshl_ini(true, true));
    };
    if raw.trim().is_empty() {
        return Some(generate_fresh_winpeshl_ini(true, true));
    }
    if raw.to_ascii_lowercase().contains("sxpc-fasthddclone.exe") {
        return None;
    }

    let mut out = Vec::new();
    let mut has_launch_apps = false;
    let mut inserted = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        out.push(trimmed_end_cr(line).to_string());
        if trimmed.eq_ignore_ascii_case("[LaunchApps]") {
            has_launch_apps = true;
            if !inserted {
                out.push(sxpc_line.to_string());
                inserted = true;
            }
        }
    }
    if !has_launch_apps {
        out.push(String::new());
        out.push("[LaunchApps]".to_string());
        out.push(sxpc_line.to_string());
    }
    let mut joined = out.join("\r\n");
    joined.push_str("\r\n");
    Some(joined)
}

fn trimmed_end_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// 解析使用者輸入的既有 WinPE 路徑（可為 `.wim` 檔或隨身碟/ISO 根目錄）。
///
/// 會自動依序探測 `sources/boot.wim`、`boot/boot.wim`、`WEPE/WEPE64.WIM`、`WEPE/WEPE.WIM`、`boot.wim`
/// （支援不分大小寫搜尋），並明確拒絕 `.esd` 唯讀壓縮檔。
pub fn resolve_existing_wim_path(input: &Path) -> Result<PathBuf, CloneError> {
    if !input.exists() {
        return Err(CloneError::InvalidParameter(format!(
            "找不到指定的 WinPE 隨身碟或映像路徑：{}",
            input.display()
        )));
    }
    if input.is_file() {
        let ext = input
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "esd" {
            return Err(CloneError::Unsupported(
                "偵測到 .esd 格式映像（DISM 不支援直接掛載寫入 .esd）。請先轉存為 .wim 後再注入。"
                    .to_string(),
            ));
        }
        if ext != "wim" {
            return Err(CloneError::InvalidParameter(format!(
                "不支援的映像副檔名「.{}」，請選擇 .wim 檔案或 WinPE 隨身碟根目錄。",
                ext
            )));
        }
        return Ok(input.to_path_buf());
    }

    let candidates: &[&[&str]] = &[
        &["sources", "boot.wim"],
        &["boot", "boot.wim"],
        &["WEPE", "WEPE64.WIM"],
        &["WEPE", "WEPE.WIM"],
        &["boot.wim"],
    ];
    for segments in candidates {
        if let Some(found) = find_path_case_insensitive(input, segments) {
            return Ok(found);
        }
    }

    Err(CloneError::InvalidParameter(format!(
        "在 {} 下找不到可注入的 WinPE 映像（已搜尋 sources\\boot.wim、boot\\boot.wim、WEPE\\WEPE64.WIM、WEPE\\WEPE.WIM、boot.wim）。",
        input.display()
    )))
}

fn find_path_case_insensitive(base: &Path, segments: &[&str]) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    for seg in segments {
        if let Ok(entries) = std::fs::read_dir(&cur) {
            let mut matched = None;
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(seg)
                {
                    matched = Some(entry.path());
                    break;
                }
            }
            cur = matched?;
            continue;
        }
        let direct = cur.join(seg);
        if direct.exists() {
            cur = direct;
        } else {
            return None;
        }
    }
    cur.is_file().then_some(cur)
}

/// 與系統語系無關地解析 `reagentc /info` 輸出中的 `\\?\GLOBALROOT\...` WinRE 路徑。
pub fn parse_reagentc_winre_dir(output: &str) -> Option<String> {
    for line in output.lines() {
        if let Some(pos) = line.find(r"\\?\GLOBALROOT\") {
            let tail = line[pos..].trim();
            // 移除可能尾隨的全形/半形空白或說明符號
            let path = tail
                .split(['\r', '\n', '\t'])
                .next()
                .unwrap_or(tail)
                .trim()
                .trim_end_matches('\\');
            if path.len() > r"\\?\GLOBALROOT\".len() {
                return Some(path.to_string());
            }
        }
    }
    None
}
