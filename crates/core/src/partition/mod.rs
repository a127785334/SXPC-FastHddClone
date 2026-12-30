//! MBR / GPT 分割表解析與 4K 對齊分析。

pub mod align_shift;
pub mod alignment;
pub mod convert;
pub mod gpt;
pub mod mbr;
pub mod writer;

use crate::disk::BlockDevice;
use crate::error::CloneError;
use alignment::AlignmentStatus;
use serde::{Deserialize, Serialize};

/// 分割表格式類型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartitionStyle {
    /// 傳統 Master Boot Record
    Mbr,
    /// GUID Partition Table (UEFI)
    Gpt,
    /// 尚未初始化或全零 / 無有效簽章
    Uninitialized,
}

impl PartitionStyle {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Mbr => "MBR",
            Self::Gpt => "GPT",
            Self::Uninitialized => "未初始化 / RAW",
        }
    }
}

/// 視覺化著色與智慧規則使用的分割區分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartitionCategory {
    Efi,
    Msr,
    WindowsData,
    WinRe,
    Linux,
    Swap,
    Extended,
    Other,
}

/// 單一分割區摘要資訊。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionInfo {
    /// 序號（1 起算）
    pub index: u32,
    /// 分割區名稱（GPT UTF-16LE 名稱或 MBR 自動命名）
    pub name: String,
    /// 繁體中文檔案系統/類型說明
    pub type_label: String,
    /// 起始 LBA（以邏輯磁區為單位）
    pub start_lba: u64,
    /// 總磁區數（以邏輯磁區為單位）
    pub sector_count: u64,
    /// 起始位元組偏移
    pub start_bytes: u64,
    /// 分割區位元組容量
    pub size_bytes: u64,
    /// 是否為可開機 / Active 分割區
    pub bootable: bool,
    /// 4K / 1MiB 對齊檢測結果
    pub alignment: AlignmentStatus,
    /// 視覺化分類
    pub category: PartitionCategory,
    /// 若為邏輯分割區（EBR）則標記 true
    pub is_logical: bool,
    /// GPT Type GUID（或 MBR 類型碼十六進位）
    pub type_id: String,
}

/// 磁碟上未配置空間區段。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskRegion {
    pub start_bytes: u64,
    pub size_bytes: u64,
}

/// 整顆磁碟的分割表分析結果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionTableInfo {
    pub style: PartitionStyle,
    /// MBR 磁碟簽章 (`0xXXXXXXXX`) 或 GPT Disk GUID
    pub disk_signature_or_guid: String,
    pub partitions: Vec<PartitionInfo>,
    pub warnings: Vec<String>,
    pub unallocated_regions: Vec<DiskRegion>,
}

impl PartitionTableInfo {
    /// 檢查是否存在任何未 4K 對齊的分割區（排除 MSR 與 0 容量項目）。
    pub fn has_misaligned_partitions(&self) -> bool {
        self.partitions.iter().any(|p| {
            p.size_bytes > 0
                && !matches!(
                    p.category,
                    PartitionCategory::Extended | PartitionCategory::Msr
                )
                && !p.alignment.is_aligned()
        })
    }

    /// 摘要所有非容器分割區的 4K 對齊狀態。
    pub fn overall_alignment_label_zh(&self) -> &'static str {
        match self.style {
            PartitionStyle::Uninitialized => "無分割區",
            _ if self.partitions.is_empty() => "無分割區",
            _ if self.has_misaligned_partitions() => "存在未對齊",
            _ => "全部 4K 已對齊",
        }
    }
}

/// 依據實際分割區清單計算未配置空間（排除 Extended 容器避免重複扣算）。
pub fn compute_unallocated_regions(
    disk_size: u64,
    first_usable_byte: u64,
    last_usable_byte_excl: u64,
    partitions: &[PartitionInfo],
) -> Vec<DiskRegion> {
    let start_bound = first_usable_byte.min(disk_size);
    let end_bound = last_usable_byte_excl.min(disk_size);
    if end_bound <= start_bound {
        return Vec::new();
    }

    let mut spans: Vec<(u64, u64)> = partitions
        .iter()
        .filter(|p| !matches!(p.category, PartitionCategory::Extended) && p.size_bytes > 0)
        .filter_map(|p| {
            let s = p.start_bytes.max(start_bound);
            let e = p.start_bytes.saturating_add(p.size_bytes).min(end_bound);
            (e > s).then_some((s, e))
        })
        .collect();

    spans.sort_by_key(|&(s, _)| s);

    let mut gaps = Vec::new();
    let mut cursor = start_bound;
    const MIN_GAP_BYTES: u64 = 1024 * 1024; // 小於 1MiB 邊界間隙不列為未配置空間

    for (s, e) in spans {
        if s > cursor && s - cursor >= MIN_GAP_BYTES {
            gaps.push(DiskRegion {
                start_bytes: cursor,
                size_bytes: s - cursor,
            });
        }
        if e > cursor {
            cursor = e;
        }
    }

    if end_bound > cursor && end_bound - cursor >= MIN_GAP_BYTES {
        gaps.push(DiskRegion {
            start_bytes: cursor,
            size_bytes: end_bound - cursor,
        });
    }

    gaps
}

/// 解析區塊裝置的 MBR / GPT 分割表並自動評估 4K 對齊。
pub fn analyze_partition_table(dev: &dyn BlockDevice) -> Result<PartitionTableInfo, CloneError> {
    let sector_size = dev.logical_sector_size().max(512) as u64;
    let disk_size = dev.size_bytes();

    if disk_size < sector_size {
        return Ok(PartitionTableInfo {
            style: PartitionStyle::Uninitialized,
            disk_signature_or_guid: String::new(),
            partitions: Vec::new(),
            warnings: vec!["磁碟容量小於單一磁區，無法解析分割表。".to_string()],
            unallocated_regions: Vec::new(),
        });
    }

    // 先讀取 LBA 0（MBR 或 Protective MBR）
    let mut lba0 = vec![0u8; sector_size as usize];
    dev.read_at(0, &mut lba0)?;

    let mbr_sig_valid = lba0.len() >= 512 && lba0[510] == 0x55 && lba0[511] == 0xAA;
    let has_protective_mbr = mbr_sig_valid && mbr::is_protective_mbr(&lba0[..512]);

    // 若具 Protective MBR 或 LBA 1 存在有效 GPT 簽章，優先走 GPT 解析
    if disk_size >= sector_size * 2 {
        let mut lba1 = vec![0u8; sector_size as usize];
        if dev.read_at(sector_size, &mut lba1).is_ok()
            && (has_protective_mbr || gpt::has_gpt_signature(&lba1))
        {
            match gpt::parse_gpt(dev, has_protective_mbr) {
                Ok(info) => return Ok(info),
                Err(err) => {
                    if has_protective_mbr {
                        // Protective MBR 存在但主/備份 GPT 皆損壞
                        return Ok(PartitionTableInfo {
                            style: PartitionStyle::Uninitialized,
                            disk_signature_or_guid: String::new(),
                            partitions: Vec::new(),
                            warnings: vec![format!(
                                "偵測到 GPT 保護性 MBR，但主/備份 GPT 表頭皆無法解析：{}",
                                err
                            )],
                            unallocated_regions: vec![DiskRegion {
                                start_bytes: 0,
                                size_bytes: disk_size,
                            }],
                        });
                    }
                }
            }
        }
    }

    // 退回傳統 MBR 解析
    if mbr_sig_valid {
        return mbr::parse_mbr(dev, &lba0[..512]);
    }

    Ok(PartitionTableInfo {
        style: PartitionStyle::Uninitialized,
        disk_signature_or_guid: String::new(),
        partitions: Vec::new(),
        warnings: Vec::new(),
        unallocated_regions: vec![DiskRegion {
            start_bytes: 0,
            size_bytes: disk_size,
        }],
    })
}
