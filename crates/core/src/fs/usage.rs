//! 統一分割區檔案系統偵測與全碟已用空間分析報表（供智慧克隆規劃與 CLI `analyze-usage` 使用）。

use super::fat32::analyze_fat32_partition;
use super::ntfs::{analyze_ntfs_partition, ByteRange};
use crate::disk::BlockDevice;
use crate::error::CloneError;
use crate::partition::{analyze_partition_table, PartitionCategory, PartitionInfo, PartitionStyle};
use serde::{Deserialize, Serialize};

/// 偵測到之分割區檔案系統種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FsDetectedKind {
    Ntfs,
    Fat32,
    ExFat,
    Unknown,
}

impl FsDetectedKind {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Ntfs => "NTFS",
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Unknown => "其他/未識別",
        }
    }
}

/// 單一分割區空間與可智慧縮容分析結果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionUsageReport {
    pub partition: PartitionInfo,
    pub fs_kind: FsDetectedKind,
    pub used_bytes: Option<u64>,
    pub last_used_byte_end: Option<u64>,
    pub min_safe_size_bytes: u64,
    pub shrinkable_directly: bool,
    #[serde(skip_serializing)]
    pub used_extents: Option<Vec<ByteRange>>,
    pub note: String,
}

/// 整顆磁碟的智慧克隆空間分析報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskUsageReport {
    pub style: PartitionStyle,
    pub disk_size_bytes: u64,
    pub total_used_bytes: u64,
    pub min_target_bytes_estimate: u64,
    pub partitions: Vec<PartitionUsageReport>,
}

/// 讀取分割區 VBR (LBA 0) 快速辨識 NTFS / FAT32 / exFAT。
pub fn detect_fs_kind(dev: &dyn BlockDevice, start_bytes: u64) -> FsDetectedKind {
    let mut vbr = vec![0u8; dev.logical_sector_size().max(512) as usize];
    if dev.read_at(start_bytes, &mut vbr).is_err() || vbr.len() < 90 {
        return FsDetectedKind::Unknown;
    }
    if &vbr[3..11] == b"NTFS    " {
        return FsDetectedKind::Ntfs;
    }
    if &vbr[3..11] == b"EXFAT   " {
        return FsDetectedKind::ExFat;
    }
    if &vbr[82..90] == b"FAT32   " {
        return FsDetectedKind::Fat32;
    }
    FsDetectedKind::Unknown
}

/// 分析整顆磁碟所有分割區的實際已使用空間與有效資料尾端位置。
pub fn analyze_disk_usage(dev: &dyn BlockDevice) -> Result<DiskUsageReport, CloneError> {
    let table = analyze_partition_table(dev)?;
    let mut reports = Vec::new();
    let mut total_used = 0u64;
    let mut min_target = 4 * 1024 * 1024u64; // GPT 首尾保留 + 對齊餘裕

    for p in table.partitions {
        if matches!(p.category, PartitionCategory::Extended) || p.size_bytes == 0 {
            continue;
        }
        let fs_kind = detect_fs_kind(dev, p.start_bytes);
        let rep = match fs_kind {
            FsDetectedKind::Ntfs => {
                match analyze_ntfs_partition(dev, p.start_bytes, p.size_bytes) {
                    Ok(u) => {
                        total_used += u.used_bytes;
                        let safe_min = u.last_used_byte_end.max(u.used_bytes);
                        min_target += safe_min.div_ceil(1024 * 1024) * 1024 * 1024;
                        PartitionUsageReport {
                            partition: p,
                            fs_kind,
                            used_bytes: Some(u.used_bytes),
                            last_used_byte_end: Some(u.last_used_byte_end),
                            min_safe_size_bytes: safe_min,
                            shrinkable_directly: true,
                            used_extents: Some(u.used_extents),
                            note: "已解析 NTFS $Bitmap，支援跳過空白極速複製".to_string(),
                        }
                    }
                    Err(e) => {
                        total_used += p.size_bytes;
                        min_target += p.size_bytes;
                        PartitionUsageReport {
                            partition: p.clone(),
                            fs_kind,
                            used_bytes: None,
                            last_used_byte_end: None,
                            min_safe_size_bytes: p.size_bytes,
                            shrinkable_directly: false,
                            used_extents: None,
                            note: format!("NTFS $Bitmap 解析失敗，將改用完整複製：{}", e),
                        }
                    }
                }
            }
            FsDetectedKind::Fat32 => {
                match analyze_fat32_partition(dev, p.start_bytes, p.size_bytes) {
                    Ok(u) => {
                        total_used += u.used_bytes;
                        let safe_min = u.last_used_byte_end.max(u.used_bytes);
                        min_target += safe_min.div_ceil(1024 * 1024) * 1024 * 1024;
                        PartitionUsageReport {
                            partition: p,
                            fs_kind,
                            used_bytes: Some(u.used_bytes),
                            last_used_byte_end: Some(u.last_used_byte_end),
                            min_safe_size_bytes: safe_min,
                            shrinkable_directly: true,
                            used_extents: Some(u.used_extents),
                            note: "已解析 FAT32 配置表，支援跳過空白複製".to_string(),
                        }
                    }
                    Err(e) => {
                        total_used += p.size_bytes;
                        min_target += p.size_bytes;
                        PartitionUsageReport {
                            partition: p.clone(),
                            fs_kind,
                            used_bytes: None,
                            last_used_byte_end: None,
                            min_safe_size_bytes: p.size_bytes,
                            shrinkable_directly: false,
                            used_extents: None,
                            note: format!("FAT32 解析失敗，將改用完整複製：{}", e),
                        }
                    }
                }
            }
            _ => {
                total_used += p.size_bytes;
                min_target += p.size_bytes;
                PartitionUsageReport {
                    partition: p.clone(),
                    fs_kind,
                    used_bytes: None,
                    last_used_byte_end: None,
                    min_safe_size_bytes: p.size_bytes,
                    shrinkable_directly: false,
                    used_extents: None,
                    note: "非 NTFS/FAT32 或保留區，將採完整逐扇區複製".to_string(),
                }
            }
        };
        reports.push(rep);
    }

    Ok(DiskUsageReport {
        style: table.style,
        disk_size_bytes: dev.size_bytes(),
        total_used_bytes: total_used,
        min_target_bytes_estimate: min_target,
        partitions: reports,
    })
}
