//! 多層防誤寫安全檢查（阻止誤覆寫運作中系統碟、同碟對烤、唯讀裝置與容量不足目標碟）。

use crate::disk::DiskInfo;
use crate::error::CloneError;
use crate::text_zhtw::format_bytes_human;
use serde::{Deserialize, Serialize};

/// 通過安全檢查後的風險提示摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetySummary {
    pub warnings: Vec<String>,
    pub effective_copy_bytes: u64,
}

/// 驗證來源磁碟與目標磁碟是否允許執行對烤。
pub fn validate_clone_safety(
    src: &DiskInfo,
    dst: &DiskInfo,
    is_winpe: bool,
    allow_truncate: bool,
) -> Result<SafetySummary, CloneError> {
    let mut warnings = Vec::new();

    if src.device_path == dst.device_path {
        return Err(CloneError::SafetyBlocked(
            "來源硬碟與目標硬碟不能是同一顆裝置！".to_string(),
        ));
    }

    if dst.is_readonly {
        return Err(CloneError::SafetyBlocked(
            "目標硬碟處於唯讀狀態（可能已開啟防寫開關或唯讀掛載），無法寫入。".to_string(),
        ));
    }

    if !is_winpe && dst.is_system_disk {
        return Err(CloneError::SafetyBlocked(
            "目標硬碟是目前執行中 Windows 的系統碟！為避免系統毀損，桌面模式已硬鎖禁止覆寫；如需覆寫系統碟請改由 WinPE 開機救援環境執行。"
                .to_string(),
        ));
    }

    if src.size_bytes == 0 || dst.size_bytes == 0 {
        return Err(CloneError::SafetyBlocked(
            "來源或目標磁碟容量回報為 0，無法執行對烤。".to_string(),
        ));
    }

    if !allow_truncate && dst.size_bytes < src.size_bytes {
        return Err(CloneError::SafetyBlocked(format!(
            "目標硬碟容量（{}）小於來源硬碟容量（{}）。M1 目前為 1:1 逐扇區對烤模式，請選擇容量大於或等於來源的目標碟；「大容量烤到小容量」智慧縮容功能將於 M3 推出。",
            format_bytes_human(dst.size_bytes),
            format_bytes_human(src.size_bytes)
        )));
    }

    if dst.size_bytes > src.size_bytes {
        warnings.push(format!(
            "目標硬碟容量（{}）大於來源硬碟（{}），1:1 對烤後尾端多餘空間將保持未配置（M3 將加入自動延展功能）。",
            format_bytes_human(dst.size_bytes),
            format_bytes_human(src.size_bytes)
        ));
    }

    if !is_winpe && src.is_system_disk {
        warnings.push(
            "警告：來源為目前運作中之系統碟，M1 建議於 WinPE 離線環境對烤以確保檔案一致性（VSS 熱克隆將於 M4 加入）。"
                .to_string(),
        );
    }

    if is_winpe && dst.is_system_disk {
        warnings.push(
            "提示：您目前位於 WinPE 環境，已允許寫入標記為系統碟之裝置，請務必再次核對序號與容量！"
                .to_string(),
        );
    }

    if matches!(
        src.smart_health,
        crate::disk::SmartHealthStatus::Critical(_)
    ) {
        warnings.push(
            "來源硬碟 S.M.A.R.T. 回報即將故障，建議啟用「遇壞軌跳過並補零」以搶救最大資料量。"
                .to_string(),
        );
    }

    if src.logical_sector_size != dst.logical_sector_size {
        warnings.push(format!(
            "警告：來源邏輯磁區大小（{}B）與目標（{}B）不同，傳統開機分割表可能需重新調整。",
            src.logical_sector_size, dst.logical_sector_size
        ));
    }

    let effective_copy_bytes = src.size_bytes.min(dst.size_bytes);
    Ok(SafetySummary {
        warnings,
        effective_copy_bytes,
    })
}
