//! 跨平台區塊裝置抽象層與磁碟中繼資料型別。

pub mod file_device;
pub mod overlay_device;
#[cfg(windows)]
pub mod windows_disk;

use crate::error::CloneError;
use crate::partition::PartitionTableInfo;
use serde::{Deserialize, Serialize};

/// 可進行隨機偏移讀寫的底層區塊裝置介面（實體硬碟或虛擬映像檔）。
pub trait BlockDevice: Send + Sync {
    /// 裝置總容量（位元組）。
    fn size_bytes(&self) -> u64;
    /// 邏輯磁區大小（常見 512 或 4096 位元組）。
    fn logical_sector_size(&self) -> u32;
    /// 實體磁區大小（常見 512 或 4096 位元組；512e 硬碟邏輯 512、實體 4096）。
    fn physical_sector_size(&self) -> u32;
    /// 從指定位元組偏移量讀取資料至 `buf`，回傳實際讀取位元組數。
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, CloneError>;
    /// 將 `buf` 寫入指定位元組偏移量，回傳實際寫入位元組數。
    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize, CloneError>;
    /// 將所有尚未落盤的寫入同步至硬碟實體介質。
    fn flush(&self) -> Result<(), CloneError>;
}

/// 硬碟匯流排介面類型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusType {
    Nvme,
    Sata,
    Sas,
    Usb,
    Scsi,
    Ata,
    Virtual,
    Unknown,
}

impl BusType {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Nvme => "NVMe",
            Self::Sata => "SATA",
            Self::Sas => "SAS",
            Self::Usb => "USB",
            Self::Scsi => "SCSI",
            Self::Ata => "IDE/ATA",
            Self::Virtual => "虛擬映像",
            Self::Unknown => "未知",
        }
    }

    /// 依介面類型建議預設 I/O 緩衝區大小（位元組）。
    pub fn recommended_chunk_size(&self) -> usize {
        match self {
            Self::Nvme => 8 * 1024 * 1024, // 8 MiB
            Self::Sata | Self::Sas | Self::Scsi | Self::Virtual => 4 * 1024 * 1024, // 4 MiB
            Self::Usb | Self::Ata | Self::Unknown => 2 * 1024 * 1024, // 2 MiB
        }
    }
}

/// S.M.A.R.T. 健康預檢狀態（M1 基礎版）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartHealthStatus {
    /// 良好
    Healthy,
    /// 警告
    Warning(String),
    /// 危險（硬體預測即將故障）
    Critical(String),
    /// 無法取得（例如虛擬磁碟或部分 USB 橋接晶片不支援穿透）
    Unavailable,
}

impl SmartHealthStatus {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Healthy => "良好",
            Self::Warning(_) => "警告",
            Self::Critical(_) => "異常危險",
            Self::Unavailable => "無資料",
        }
    }
}

/// 完整磁碟資訊摘要（供 CLI 表格、GUI 畫布與安全檢查使用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfo {
    /// 磁碟編號（例如 Windows `PhysicalDrive0` 對應 `0`）
    pub index: u32,
    /// 裝置路徑（例如 `\\.\PhysicalDrive0` 或映像檔路徑）
    pub device_path: String,
    /// 型號名稱
    pub model: String,
    /// 序號
    pub serial: String,
    /// 匯流排介面類型
    pub bus_type: BusType,
    /// 總容量（位元組）
    pub size_bytes: u64,
    /// 邏輯磁區大小
    pub logical_sector_size: u32,
    /// 實體磁區大小
    pub physical_sector_size: u32,
    /// 是否為可移除裝置
    pub is_removable: bool,
    /// 是否為目前執行中 Windows 的系統碟
    pub is_system_disk: bool,
    /// 是否唯讀
    pub is_readonly: bool,
    /// S.M.A.R.T. 健康狀態
    pub smart_health: SmartHealthStatus,
    /// 解析出的 MBR / GPT 分割表資訊
    pub partition_table: PartitionTableInfo,
}
