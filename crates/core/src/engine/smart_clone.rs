//! M3 智慧克隆引擎：支援小烤大（跳過空白 + 後移 WinRE 擴展主分割區）、大烤小（依 NTFS/FAT32
//! 已用空間與尾端叢集邊界安全縮容）、Disk GUID/簽章防衝突重配與 NTFS Boot Sector 邊界同步。

use super::clone_1to1::{read_chunk_resilient, BadSectorPolicy, ClonePhase};
use super::ring_buffer::AlignedBuffer;
use crate::disk::BlockDevice;
use crate::error::CloneError;
use crate::fs::{
    analyze_disk_usage, coalesce_byte_ranges, update_ntfs_boot_total_sectors, ByteRange,
    FsDetectedKind, DEFAULT_COALESCE_GAP_BYTES,
};
use crate::partition::alignment::{ALIGN_1MIB_BYTES, ALIGN_4K_BYTES};
use crate::partition::writer::{
    generate_uuid_v4_bytes, gpt_layout_bounds, read_existing_gpt_entry_specs, write_gpt_table,
    GptEntrySpec,
};
use crate::partition::{analyze_partition_table, PartitionCategory, PartitionInfo, PartitionStyle};
use crate::text_zhtw::format_bytes_human;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// 智慧克隆模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmartCloneMode {
    /// 自動判定：目標 >= 來源走 `SmallToLarge`，目標 < 來源走 `LargeToSmall`
    Auto,
    /// 小容量烤到大容量（跳過空白 + 可後移 WinRE 並擴展主系統區）
    SmallToLarge,
    /// 大容量烤到小容量（嚴格檢查已用空間與尾端資料叢集邊界後縮容）
    LargeToSmall,
}

impl SmartCloneMode {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Auto => "自動判斷 (小烤大 / 大烤小)",
            Self::SmallToLarge => "小烤大 (跳過空白 + 後移 WinRE 擴展)",
            Self::LargeToSmall => "大烤小 (依已用空間安全縮容)",
        }
    }
}

/// 智慧克隆執行參數。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartCloneOptions {
    pub mode: SmartCloneMode,
    /// 是否自動將主分割區後方的 WinRE / 復原分割區平移至目標碟最尾端（騰出連續空間供 C 槽擴展）
    pub relocate_trailing_winre: bool,
    /// 是否於目標碟重新產生 Disk GUID / Partition Unique GUID 或 MBR 簽章（避免雙碟同機離線衝突）
    pub regenerate_target_disk_guid: bool,
    /// 單塊讀寫緩衝區大小（預設 4 MiB，自動對齊 4 KiB）
    pub chunk_size: usize,
    /// 讀取壞軌處置策略
    pub bad_sector_policy: BadSectorPolicy,
    /// 是否於克隆後觸發 Windows 開機引導修復（由 Windows 層呼叫 `windows_boot` 執行）
    pub repair_windows_boot: bool,
}

impl Default for SmartCloneOptions {
    fn default() -> Self {
        Self {
            mode: SmartCloneMode::Auto,
            relocate_trailing_winre: true,
            regenerate_target_disk_guid: true,
            chunk_size: 4 * 1024 * 1024,
            bad_sector_policy: BadSectorPolicy::SkipAndZero { max_retries: 2 },
            repair_windows_boot: false,
        }
    }
}

/// 單一分割區之搬移與容量規劃。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionTransferPlan {
    pub source: PartitionInfo,
    pub dst_start_bytes: u64,
    pub dst_size_bytes: u64,
    pub fs_kind: FsDetectedKind,
    pub smart_extents_count: Option<usize>,
    pub used_bytes: Option<u64>,
    pub last_used_byte_end: Option<u64>,
    pub action_label: String,
    #[serde(skip_serializing)]
    extents: Option<Vec<ByteRange>>,
}

/// 整顆磁碟之智慧克隆前置規劃與安全評估。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartClonePlan {
    pub effective_mode: SmartCloneMode,
    pub source_style: PartitionStyle,
    pub target_style: PartitionStyle,
    pub source_size: u64,
    pub target_size: u64,
    pub transfers: Vec<PartitionTransferPlan>,
    pub estimated_copy_bytes: u64,
    pub estimated_skip_bytes: u64,
    pub warnings: Vec<String>,
    pub blocking_reasons: Vec<String>,
    pub eligible: bool,
}

/// 智慧克隆即時進度。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartCloneProgress {
    pub bytes_processed: u64,
    pub total_bytes: u64,
    pub bytes_written: u64,
    pub free_bytes_skipped: u64,
    pub current_partition: String,
    pub bad_sector_count: usize,
    pub current_speed_mbps: f64,
    pub average_speed_mbps: f64,
    pub eta_seconds: Option<u64>,
    pub phase: ClonePhase,
}

/// 智慧克隆完成總結報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartCloneReport {
    pub effective_mode: SmartCloneMode,
    pub source_size: u64,
    pub target_size: u64,
    pub bytes_written: u64,
    pub free_bytes_skipped: u64,
    pub target_disk_id: String,
    pub expanded_ntfs_partitions: Vec<(u64, u64)>,
    pub bad_sectors: Vec<u64>,
    pub elapsed_secs: f64,
    pub avg_speed_mbps: f64,
    pub warnings: Vec<String>,
}

fn align_up(val: u64, align: u64) -> u64 {
    if align == 0 {
        return val;
    }
    val.div_ceil(align) * align
}

fn align_down(val: u64, align: u64) -> u64 {
    if align == 0 {
        return val;
    }
    (val / align) * align
}

fn read_ntfs_bps(dev: &dyn BlockDevice, start_bytes: u64) -> u64 {
    let lss = dev.logical_sector_size().max(512) as usize;
    let mut boot = vec![0u8; lss];
    if dev.read_at(start_bytes, &mut boot).is_ok()
        && boot.len() >= 13
        && &boot[3..11] == b"NTFS    "
    {
        let bps = u16::from_le_bytes([boot[11], boot[12]]) as u64;
        if matches!(bps, 512 | 1024 | 2048 | 4096) {
            return bps;
        }
    }
    lss as u64
}

fn clamp_and_coalesce_extents(extents: &[ByteRange], limit: u64) -> Vec<ByteRange> {
    let mut clipped = Vec::with_capacity(extents.len());
    for r in extents {
        if r.offset >= limit || r.len == 0 {
            continue;
        }
        let len = r.len.min(limit - r.offset);
        clipped.push(ByteRange {
            offset: r.offset,
            len,
        });
    }
    coalesce_byte_ranges(clipped, DEFAULT_COALESCE_GAP_BYTES)
}

fn sum_extents(extents: &[ByteRange]) -> u64 {
    extents
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.len))
}

fn resolve_effective_mode(mode: SmartCloneMode, src_size: u64, dst_size: u64) -> SmartCloneMode {
    match mode {
        SmartCloneMode::Auto => {
            if dst_size >= src_size {
                SmartCloneMode::SmallToLarge
            } else {
                SmartCloneMode::LargeToSmall
            }
        }
        other => other,
    }
}

/// 依據來源磁碟分割表與檔案系統使用率，規劃智慧克隆（小烤大 / 大烤小）搬移方案與安全檢查。
pub fn plan_smart_clone(
    src: &dyn BlockDevice,
    dst_size_bytes: u64,
    dst_lss: u32,
    opts: &SmartCloneOptions,
) -> Result<SmartClonePlan, CloneError> {
    let src_size = src.size_bytes();
    let lss = dst_lss.max(512) as u64;
    let effective_mode = resolve_effective_mode(opts.mode, src_size, dst_size_bytes);
    let mut warnings = Vec::new();
    let mut blocking_reasons = Vec::new();

    if dst_size_bytes == 0 || src_size == 0 {
        return Err(CloneError::InvalidParameter(
            "來源或目標磁碟容量不能為 0。".to_string(),
        ));
    }

    let usage = analyze_disk_usage(src)?;
    let source_style = usage.style;
    if matches!(source_style, PartitionStyle::Uninitialized) {
        return Ok(SmartClonePlan {
            effective_mode,
            source_style,
            target_style: source_style,
            source_size: src_size,
            target_size: dst_size_bytes,
            transfers: Vec::new(),
            estimated_copy_bytes: 0,
            estimated_skip_bytes: 0,
            warnings,
            blocking_reasons: vec![
                "來源磁碟尚未初始化（RAW / 無有效 MBR 或 GPT 分割表），無法執行智慧克隆；請改用 1:1 逐扇區對烤。"
                    .to_string(),
            ],
            eligible: false,
        });
    }

    let src_table = analyze_partition_table(src)?;
    if matches!(source_style, PartitionStyle::Mbr)
        && src_table
            .partitions
            .iter()
            .any(|p| p.is_logical || matches!(p.category, PartitionCategory::Extended))
    {
        blocking_reasons.push(
            "來源 MBR 磁碟包含延伸/邏輯分割區（EBR 鏈結）。為避免破壞邏輯分割表，智慧克隆目前不直接重排 EBR；請先使用「MBR↔GPT 無損轉換」轉為 GPT，或改用 1:1 對烤。"
                .to_string(),
        );
    }
    if matches!(source_style, PartitionStyle::Mbr) && src_table.partitions.len() > 4 {
        blocking_reasons.push("來源 MBR 主分割區數量異常超過 4 個。".to_string());
    }

    let dst_total_lbas = dst_size_bytes / lss;
    let (usable_start, usable_end) = match source_style {
        PartitionStyle::Gpt => match gpt_layout_bounds(dst_total_lbas, lss) {
            Ok((_, first_u, last_u, _)) => (first_u * lss, (last_u + 1) * lss),
            Err(e) => {
                blocking_reasons.push(e.to_string());
                (ALIGN_1MIB_BYTES, dst_size_bytes)
            }
        },
        PartitionStyle::Mbr => {
            let max_mbr_bytes = (u32::MAX as u64).saturating_mul(lss);
            let end = dst_total_lbas.saturating_mul(lss).min(max_mbr_bytes);
            if dst_total_lbas > u32::MAX as u64 {
                warnings.push(
                    "目標磁碟容量超過 2 TiB，MBR 分割表僅能定址前 2 TiB，建議日後轉換為 GPT。"
                        .to_string(),
                );
            }
            (ALIGN_1MIB_BYTES.min(end), end)
        }
        PartitionStyle::Uninitialized => unreachable!(),
    };

    let mut parts = usage.partitions;
    parts.sort_by_key(|p| p.partition.start_bytes);

    if parts.is_empty() {
        blocking_reasons.push("來源磁碟分割表內沒有任何有效分割區。".to_string());
        return Ok(SmartClonePlan {
            effective_mode,
            source_style,
            target_style: source_style,
            source_size: src_size,
            target_size: dst_size_bytes,
            transfers: Vec::new(),
            estimated_copy_bytes: 0,
            estimated_skip_bytes: 0,
            warnings,
            blocking_reasons,
            eligible: false,
        });
    }

    // 選出要自動擴展 / 縮容的主分割區
    let primary_idx = match effective_mode {
        SmartCloneMode::LargeToSmall => parts
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                matches!(p.partition.category, PartitionCategory::WindowsData)
                    && p.shrinkable_directly
            })
            .max_by_key(|(_, p)| p.partition.size_bytes)
            .or_else(|| {
                parts
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.shrinkable_directly)
                    .max_by_key(|(_, p)| p.partition.size_bytes)
            })
            .or_else(|| {
                parts
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| matches!(p.partition.category, PartitionCategory::WindowsData))
                    .max_by_key(|(_, p)| p.partition.size_bytes)
            })
            .map(|(i, _)| i)
            .unwrap_or(0),
        _ => parts
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p.partition.category, PartitionCategory::WindowsData))
            .max_by_key(|(_, p)| p.partition.size_bytes)
            .or_else(|| {
                parts
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, p)| p.partition.size_bytes)
            })
            .map(|(i, _)| i)
            .unwrap_or(0),
    };

    let unit_align = ALIGN_4K_BYTES.max(lss);
    let mut dst_starts = vec![0u64; parts.len()];
    let mut dst_sizes = vec![0u64; parts.len()];

    // 1. 排布主分割區之前的前置分割區（如 EFI / MSR）
    let mut cursor = usable_start;
    for (i, p) in parts.iter().enumerate().take(primary_idx) {
        let orig_start = p.partition.start_bytes;
        let aligned_orig = p.partition.alignment.is_aligned();
        let start = if orig_start >= cursor
            && aligned_orig
            && orig_start.saturating_add(p.partition.size_bytes) <= usable_end
        {
            orig_start
        } else {
            let mut s = align_up(cursor, ALIGN_1MIB_BYTES);
            if s.saturating_add(p.partition.size_bytes) > usable_end {
                s = align_up(cursor, unit_align);
            }
            s
        };
        let sz = align_down(p.partition.size_bytes, lss).max(lss);
        dst_starts[i] = start;
        dst_sizes[i] = sz;
        cursor = start.saturating_add(sz);
    }

    // 2. 排布主分割區之後的尾端分割區（如 WinRE 復原分割區）
    let mut tail_limit = usable_end;
    let should_relocate_tail = match effective_mode {
        SmartCloneMode::LargeToSmall => opts.relocate_trailing_winre,
        SmartCloneMode::SmallToLarge | SmartCloneMode::Auto => {
            opts.relocate_trailing_winre
                && parts[primary_idx + 1..].iter().all(|p| {
                    matches!(p.partition.category, PartitionCategory::WinRe)
                        || p.partition.size_bytes <= 4 * 1024 * 1024 * 1024
                })
        }
    };

    if primary_idx + 1 < parts.len() {
        if should_relocate_tail {
            for i in (primary_idx + 1..parts.len()).rev() {
                let p = &parts[i];
                let sz = align_down(p.partition.size_bytes, lss).max(lss);
                if tail_limit < sz {
                    blocking_reasons.push(format!(
                        "目標磁碟容量不足以容納尾端分割區「{}」（需要 {}）。",
                        p.partition.name,
                        format_bytes_human(sz)
                    ));
                    dst_starts[i] = 0;
                    dst_sizes[i] = sz;
                    continue;
                }
                let raw_start = tail_limit - sz;
                let mut start = align_down(raw_start, ALIGN_1MIB_BYTES);
                if start < cursor {
                    start = align_down(raw_start, unit_align);
                }
                dst_starts[i] = start;
                dst_sizes[i] = sz;
                tail_limit = start;
            }
        } else {
            // 不平移尾端分割區：維持原位，並限制主分割區不可覆蓋到它
            for (i, p) in parts.iter().enumerate().skip(primary_idx + 1) {
                let sz = align_down(p.partition.size_bytes, lss).max(lss);
                let start = p.partition.start_bytes;
                dst_starts[i] = start;
                dst_sizes[i] = sz;
                if start.saturating_add(sz) > usable_end {
                    blocking_reasons.push(format!(
                        "尾端分割區「{}」原始結束位置超出目標磁碟容量，請啟用「後移 WinRE/復原分割區」選項。",
                        p.partition.name
                    ));
                }
            }
            if let Some(first_tail) = dst_starts.get(primary_idx + 1) {
                tail_limit = tail_limit.min(*first_tail);
            }
            if matches!(effective_mode, SmartCloneMode::SmallToLarge)
                && parts[primary_idx + 1..]
                    .iter()
                    .any(|p| matches!(p.partition.category, PartitionCategory::WinRe))
            {
                warnings.push(
                    "已停用 WinRE 後移：主分割區將受後方 WinRE 阻擋，無法自動擴展至磁碟尾端。"
                        .to_string(),
                );
            }
        }
    }

    // 3. 排布主分割區並驗證大小安全邊界
    let primary = &parts[primary_idx];
    let orig_p_start = primary.partition.start_bytes;
    let p_start = if orig_p_start >= cursor
        && primary.partition.alignment.is_aligned()
        && orig_p_start < tail_limit
    {
        orig_p_start
    } else {
        let mut s = align_up(cursor, ALIGN_1MIB_BYTES);
        if s >= tail_limit {
            s = align_up(cursor, unit_align);
        }
        s
    };

    let avail_for_primary = tail_limit.saturating_sub(p_start);
    let max_primary_size = align_down(avail_for_primary, unit_align);
    let new_primary_size = match effective_mode {
        SmartCloneMode::SmallToLarge | SmartCloneMode::Auto => {
            if matches!(primary.fs_kind, FsDetectedKind::Ntfs) {
                max_primary_size
            } else {
                // 非 NTFS（例如 FAT32 / Linux）僅保留原容量，避免未經 resize 就寫入不一致 BPB
                if max_primary_size > primary.partition.size_bytes {
                    warnings.push(format!(
                        "主分割區「{}」為 {}，智慧擴展僅自動同步 NTFS BPB；此分割區將維持原容量 {}。",
                        primary.partition.name,
                        primary.fs_kind.label_zh(),
                        format_bytes_human(primary.partition.size_bytes)
                    ));
                }
                align_down(primary.partition.size_bytes, unit_align).min(max_primary_size)
            }
        }
        SmartCloneMode::LargeToSmall => max_primary_size.min(primary.partition.size_bytes),
    };

    dst_starts[primary_idx] = p_start;
    dst_sizes[primary_idx] = new_primary_size;

    // 檢查前置/主區/尾端是否重疊或容量不足
    if p_start < cursor
        || new_primary_size == 0
        || p_start.saturating_add(new_primary_size) > tail_limit
    {
        blocking_reasons.push(format!(
            "目標磁碟在保留前後系統分割區後，沒有足夠連續空間放置主分割區「{}」。",
            primary.partition.name
        ));
    }

    match effective_mode {
        SmartCloneMode::SmallToLarge | SmartCloneMode::Auto => {
            if new_primary_size < primary.partition.size_bytes {
                blocking_reasons.push(format!(
                    "目標主分割區可用容量（{}）小於來源（{}），無法以「小烤大」模式複製；請改選「大烤小」模式或換用更大容量硬碟。",
                    format_bytes_human(new_primary_size),
                    format_bytes_human(primary.partition.size_bytes)
                ));
            }
            if matches!(primary.fs_kind, FsDetectedKind::Ntfs)
                && new_primary_size > primary.partition.size_bytes
            {
                warnings.push(
                    "目標 NTFS 分割區邊界已擴展並保留原檔案系統結構一致；Windows 完成後將自動呼叫 FSCTL_EXTEND_VOLUME 延伸檔案系統（WinPE 或需手動時可於磁碟管理/diskpart 執行 extend filesystem）。"
                        .to_string(),
                );
            }
        }
        SmartCloneMode::LargeToSmall => {
            if !primary.shrinkable_directly {
                blocking_reasons.push(format!(
                    "大烤小安全攔截：主分割區「{}」並非可解析之 NTFS/FAT32（{}），無法驗證尾端有效資料位置，拒絕縮容。",
                    primary.partition.name, primary.note
                ));
            } else {
                let used = primary.used_bytes.unwrap_or(primary.partition.size_bytes);
                let last_end = primary
                    .last_used_byte_end
                    .unwrap_or(primary.partition.size_bytes);
                let headroom = (dst_size_bytes / 100).clamp(1024 * 1024, 64 * 1024 * 1024);
                let ntfs_backup_margin = if matches!(primary.fs_kind, FsDetectedKind::Ntfs) {
                    read_ntfs_bps(src, primary.partition.start_bytes)
                } else {
                    0
                };

                if new_primary_size < 4 * 1024 * 1024 {
                    blocking_reasons
                        .push("大烤小安全攔截：縮容後的主分割區容量小於 4 MiB。".to_string());
                }
                if used.saturating_add(headroom) > new_primary_size {
                    blocking_reasons.push(format!(
                        "大烤小安全攔截：主分割區實際已用空間（{}）加上安全餘裕（{}）超過目標可用容量（{}），請先清理檔案或更換更大容量目標碟。",
                        format_bytes_human(used),
                        format_bytes_human(headroom),
                        format_bytes_human(new_primary_size)
                    ));
                }
                if last_end.saturating_add(ntfs_backup_margin) > new_primary_size {
                    blocking_reasons.push(format!(
                        "大烤小安全攔截：偵測到尾端已配置資料叢集位於 {}（含備份 Boot Sector 需求 {}），超出目標縮容上限（{}）！為避免截斷資料造成藍屏/損毀，本工具拒絕強制截斷；請先在原系統執行 Windows 磁碟重組 / diskpart shrink（FSCTL_SHRINK_VOLUME）將尾端資料往前搬移後再重試。",
                        format_bytes_human(last_end),
                        format_bytes_human(ntfs_backup_margin),
                        format_bytes_human(new_primary_size)
                    ));
                }
                if matches!(primary.fs_kind, FsDetectedKind::Fat32)
                    && new_primary_size < primary.partition.size_bytes
                {
                    blocking_reasons.push(
                        "大烤小安全攔截：FAT32 縮容需重寫 FAT 配置表與叢集映射，目前僅支援安全縮小 NTFS 主分割區（FAT32 僅支援跳過空白複製）。"
                            .to_string(),
                    );
                }
            }
        }
    }

    // 4. 最後一道重疊與越界檢查 + 建立 TransferPlan 清單
    let mut intervals: Vec<(u64, u64, String)> = Vec::new();
    let mut transfers = Vec::with_capacity(parts.len());
    let mut est_copy = 0u64;
    let mut est_skip = 0u64;

    for (i, p) in parts.into_iter().enumerate() {
        let ds = dst_starts[i];
        let dz = dst_sizes[i];
        let de = ds.saturating_add(dz);
        if ds < usable_start || de > usable_end {
            blocking_reasons.push(format!(
                "分割區「{}」目標範圍 ({}..{}) 超出磁碟可用區間 ({}..{})。",
                p.partition.name,
                format_bytes_human(ds),
                format_bytes_human(de),
                format_bytes_human(usable_start),
                format_bytes_human(usable_end)
            ));
        }
        intervals.push((ds, de, p.partition.name.clone()));

        let copy_limit = p.partition.size_bytes.min(dz);
        let extents = p
            .used_extents
            .as_ref()
            .map(|list| clamp_and_coalesce_extents(list, copy_limit));
        let smart_extents_count = extents.as_ref().map(|v| v.len());

        if let Some(ref ex) = extents {
            let covered = sum_extents(ex);
            est_copy = est_copy.saturating_add(covered);
            est_skip = est_skip.saturating_add(p.partition.size_bytes.saturating_sub(covered));
        } else {
            est_copy = est_copy.saturating_add(copy_limit);
        }

        let moved = ds != p.partition.start_bytes;
        let resized_up = dz > p.partition.size_bytes;
        let resized_down = dz < p.partition.size_bytes;
        let action_label = match (extents.is_some(), resized_up, resized_down, moved) {
            (true, true, _, _) => "智慧複製 (跳過空白) + 擴展 NTFS".to_string(),
            (true, _, true, _) => "智慧複製 (跳過空白) + 安全縮容 NTFS".to_string(),
            (false, _, _, true) => "完整搬移 (後移至尾端 4K 對齊)".to_string(),
            (true, false, false, true) => "智慧複製 (跳過空白) + 後移對齊".to_string(),
            (true, false, false, false) => "智慧複製 (跳過空白)".to_string(),
            (false, _, _, false) => "完整複製".to_string(),
        };

        transfers.push(PartitionTransferPlan {
            source: p.partition,
            dst_start_bytes: ds,
            dst_size_bytes: dz,
            fs_kind: p.fs_kind,
            smart_extents_count,
            used_bytes: p.used_bytes,
            last_used_byte_end: p.last_used_byte_end,
            action_label,
            extents,
        });
    }

    intervals.sort_by_key(|&(s, _, _)| s);
    for w in intervals.windows(2) {
        if w[0].1 > w[1].0 {
            blocking_reasons.push(format!(
                "規劃錯誤：目標分割區「{}」與「{}」發生區間重疊！",
                w[0].2, w[1].2
            ));
        }
    }

    if opts.regenerate_target_disk_guid {
        warnings.push(
            "將自動重新產生目標碟 Disk GUID / 分割區 Unique GUID（或 MBR 簽章），避免雙碟同時連接時發生簽章衝突。"
                .to_string(),
        );
    }

    let eligible = blocking_reasons.is_empty();
    Ok(SmartClonePlan {
        effective_mode,
        source_style,
        target_style: source_style,
        source_size: src_size,
        target_size: dst_size_bytes,
        transfers,
        estimated_copy_bytes: est_copy,
        estimated_skip_bytes: est_skip,
        warnings,
        blocking_reasons,
        eligible,
    })
}

fn parse_mbr_type_byte(type_id: &str) -> u8 {
    let cleaned = type_id
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    u8::from_str_radix(cleaned, 16).unwrap_or(0x07)
}

/// 執行智慧克隆：清除目標碟首尾殘留分割表、僅搬移有效資料區間、更新 NTFS BPB 與寫入全新防衝突分割表。
pub fn execute_smart_clone<F>(
    src: Arc<dyn BlockDevice>,
    dst: Arc<dyn BlockDevice>,
    opts: &SmartCloneOptions,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<SmartCloneReport, CloneError>
where
    F: FnMut(&SmartCloneProgress),
{
    let dst_lss = dst.logical_sector_size().max(512);
    let src_lss = src.logical_sector_size().max(512) as u64;
    let plan = plan_smart_clone(src.as_ref(), dst.size_bytes(), dst_lss, opts)?;
    if !plan.eligible {
        return Err(CloneError::SafetyBlocked(plan.blocking_reasons.join("\n")));
    }

    let chunk_size = opts.chunk_size.max(4096).div_ceil(4096) * 4096;
    let mut buf = AlignedBuffer::new(chunk_size);
    let mut bad_sectors = Vec::new();
    let start_time = Instant::now();
    let mut last_tick = start_time;
    let mut last_processed = 0u64;

    let total_bytes = plan.estimated_copy_bytes.max(1);
    let mut bytes_processed = 0u64;
    let mut bytes_written = 0u64;
    let mut free_bytes_skipped = 0u64;
    let mut expanded_ntfs_partitions = Vec::new();

    // 清除目標碟首尾舊 GPT/MBR 殘留磁區
    let dst_lss_u64 = dst_lss as u64;
    let dst_total_lbas = dst.size_bytes() / dst_lss_u64;
    let (array_sectors, _, _, backup_entries_lba) = gpt_layout_bounds(dst_total_lbas, dst_lss_u64)?;
    let head_zero = vec![0u8; ((2 + array_sectors) * dst_lss_u64) as usize];
    let tail_zero = vec![0u8; ((array_sectors + 1) * dst_lss_u64) as usize];
    dst.write_at(0, &head_zero)?;
    dst.write_at(backup_entries_lba * dst_lss_u64, &tail_zero)?;

    // 依序搬移每個分割區的有效區段
    for t in &plan.transfers {
        if cancel.load(Ordering::Relaxed) {
            return Err(CloneError::Cancelled);
        }
        let copy_limit = t.source.size_bytes.min(t.dst_size_bytes);
        let part_label = format!("{} ({})", t.source.name, t.action_label);

        if let Some(ref extents) = t.extents {
            let mut covered = 0u64;
            for r in extents {
                let mut cur = 0u64;
                while cur < r.len {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(CloneError::Cancelled);
                    }
                    let step = (r.len - cur).min(chunk_size as u64) as usize;
                    let rel = r.offset + cur;
                    let valid = read_chunk_resilient(
                        src.as_ref(),
                        t.source.start_bytes + rel,
                        &mut buf[..step],
                        src_lss,
                        opts.bad_sector_policy,
                        &mut bad_sectors,
                    )?;
                    dst.write_at(t.dst_start_bytes + rel, &buf[..valid])?;
                    bytes_processed += valid as u64;
                    bytes_written += valid as u64;
                    covered += valid as u64;
                    cur += valid as u64;

                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_secs_f64();
                    if dt >= 0.1 {
                        let total_dt = now.duration_since(start_time).as_secs_f64().max(0.001);
                        let cur_mbps =
                            ((bytes_processed - last_processed) as f64 / (1024.0 * 1024.0)) / dt;
                        let avg_mbps = (bytes_processed as f64 / (1024.0 * 1024.0)) / total_dt;
                        let eta = if avg_mbps > 0.05 && total_bytes > bytes_processed {
                            Some(
                                ((total_bytes - bytes_processed) as f64
                                    / (1024.0 * 1024.0)
                                    / avg_mbps) as u64,
                            )
                        } else {
                            None
                        };
                        on_progress(&SmartCloneProgress {
                            bytes_processed: bytes_processed.min(total_bytes),
                            total_bytes,
                            bytes_written,
                            free_bytes_skipped,
                            current_partition: part_label.clone(),
                            bad_sector_count: bad_sectors.len(),
                            current_speed_mbps: cur_mbps,
                            average_speed_mbps: avg_mbps,
                            eta_seconds: eta,
                            phase: ClonePhase::Cloning,
                        });
                        last_tick = now;
                        last_processed = bytes_processed;
                    }
                }
            }
            free_bytes_skipped =
                free_bytes_skipped.saturating_add(t.source.size_bytes.saturating_sub(covered));

            // 若 NTFS 未縮小，額外拷貝尾端原始備份 Boot Sector 以保持與 $Bitmap 一致（供 FSCTL_EXTEND_VOLUME 安全延伸）
            if matches!(t.fs_kind, FsDetectedKind::Ntfs) && t.dst_size_bytes >= t.source.size_bytes
            {
                let bps = read_ntfs_bps(src.as_ref(), t.source.start_bytes);
                if t.source.size_bytes >= bps {
                    let mut bak = vec![0u8; bps as usize];
                    let rel_end = t.source.size_bytes - bps;
                    if src
                        .read_at(t.source.start_bytes + rel_end, &mut bak)
                        .is_ok()
                    {
                        dst.write_at(t.dst_start_bytes + rel_end, &bak)?;
                        bytes_written += bps;
                    }
                }
            }
        } else {
            let mut cur = 0u64;
            while cur < copy_limit {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CloneError::Cancelled);
                }
                let step = (copy_limit - cur).min(chunk_size as u64) as usize;
                let valid = read_chunk_resilient(
                    src.as_ref(),
                    t.source.start_bytes + cur,
                    &mut buf[..step],
                    src_lss,
                    opts.bad_sector_policy,
                    &mut bad_sectors,
                )?;
                dst.write_at(t.dst_start_bytes + cur, &buf[..valid])?;
                bytes_processed += valid as u64;
                bytes_written += valid as u64;
                cur += valid as u64;

                let now = Instant::now();
                let dt = now.duration_since(last_tick).as_secs_f64();
                if dt >= 0.1 {
                    let total_dt = now.duration_since(start_time).as_secs_f64().max(0.001);
                    let cur_mbps =
                        ((bytes_processed - last_processed) as f64 / (1024.0 * 1024.0)) / dt;
                    let avg_mbps = (bytes_processed as f64 / (1024.0 * 1024.0)) / total_dt;
                    let eta = if avg_mbps > 0.05 && total_bytes > bytes_processed {
                        Some(
                            ((total_bytes - bytes_processed) as f64 / (1024.0 * 1024.0) / avg_mbps)
                                as u64,
                        )
                    } else {
                        None
                    };
                    on_progress(&SmartCloneProgress {
                        bytes_processed: bytes_processed.min(total_bytes),
                        total_bytes,
                        bytes_written,
                        free_bytes_skipped,
                        current_partition: part_label.clone(),
                        bad_sector_count: bad_sectors.len(),
                        current_speed_mbps: cur_mbps,
                        average_speed_mbps: avg_mbps,
                        eta_seconds: eta,
                        phase: ClonePhase::Cloning,
                    });
                    last_tick = now;
                    last_processed = bytes_processed;
                }
            }
        }

        // NTFS 縮容需更新主與備份 Boot Sector；擴展則保留原 BPB 一致性，交由 Windows FSCTL_EXTEND_VOLUME 延伸
        if matches!(t.fs_kind, FsDetectedKind::Ntfs) {
            if t.dst_size_bytes < t.source.size_bytes {
                update_ntfs_boot_total_sectors(dst.as_ref(), t.dst_start_bytes, t.dst_size_bytes)?;
            } else if t.dst_size_bytes > t.source.size_bytes {
                expanded_ntfs_partitions.push((t.dst_start_bytes, t.dst_size_bytes));
            }
        }
    }

    on_progress(&SmartCloneProgress {
        bytes_processed: total_bytes,
        total_bytes,
        bytes_written,
        free_bytes_skipped,
        current_partition: "正在寫入分割表與防衝突 GUID/簽章…".to_string(),
        bad_sector_count: bad_sectors.len(),
        current_speed_mbps: 0.0,
        average_speed_mbps: (bytes_written as f64 / (1024.0 * 1024.0))
            / start_time.elapsed().as_secs_f64().max(0.001),
        eta_seconds: Some(0),
        phase: ClonePhase::Flushing,
    });

    // 寫入目標分割表（GPT / MBR）與防衝突 GUID / Disk Signature
    let updated_table = match plan.target_style {
        PartitionStyle::Gpt => {
            let mut src_hdr = vec![0u8; src_lss as usize];
            src.read_at(src_lss, &mut src_hdr)?;
            let mut src_disk_guid = [0u8; 16];
            if src_hdr.len() >= 72 {
                src_disk_guid.copy_from_slice(&src_hdr[56..72]);
            }
            let src_specs = read_existing_gpt_entry_specs(src.as_ref(), src_lss)?;

            let disk_guid = if opts.regenerate_target_disk_guid {
                let mut g = generate_uuid_v4_bytes(0x5358_5043_4750_5431);
                if g == src_disk_guid {
                    g = generate_uuid_v4_bytes(0x5358_5043_4750_5432);
                }
                g
            } else {
                src_disk_guid
            };

            let mut dst_specs = Vec::with_capacity(plan.transfers.len());
            for (idx, t) in plan.transfers.iter().enumerate() {
                let orig = src_specs.iter().find(|s| s.first_lba == t.source.start_lba);
                let first_lba = t.dst_start_bytes / dst_lss_u64;
                let count = t.dst_size_bytes / dst_lss_u64;
                let last_lba = first_lba + count.saturating_sub(1);
                let unique_guid = if opts.regenerate_target_disk_guid {
                    let mut u = generate_uuid_v4_bytes(first_lba ^ (idx as u64 + 1));
                    if orig.is_some_and(|o| o.unique_guid == u) {
                        u = generate_uuid_v4_bytes(first_lba ^ 0xA5A5_5A5A);
                    }
                    u
                } else {
                    orig.map(|o| o.unique_guid)
                        .unwrap_or_else(|| generate_uuid_v4_bytes(first_lba))
                };

                dst_specs.push(GptEntrySpec {
                    type_guid: orig
                        .map(|o| o.type_guid.clone())
                        .unwrap_or_else(|| t.source.type_id.clone()),
                    unique_guid,
                    first_lba,
                    last_lba,
                    attributes: orig.map(|o| o.attributes).unwrap_or(0),
                    name: orig
                        .map(|o| o.name.clone())
                        .unwrap_or_else(|| t.source.name.clone()),
                });
            }

            write_gpt_table(dst.as_ref(), disk_guid, &dst_specs)?
        }
        PartitionStyle::Mbr => {
            let mut src_mbr = vec![0u8; src_lss as usize];
            src.read_at(0, &mut src_mbr)?;
            let mut dst_mbr = vec![0u8; dst_lss_u64 as usize];
            // 保留來源 MBR 開機引導碼 (0..440)
            dst_mbr[..440].copy_from_slice(&src_mbr[..440]);
            let src_sig =
                u32::from_le_bytes([src_mbr[440], src_mbr[441], src_mbr[442], src_mbr[443]]);
            let sig = if opts.regenerate_target_disk_guid {
                let g = generate_uuid_v4_bytes(0x4D42_5233);
                let mut s = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
                if s == 0 || s == src_sig {
                    s = src_sig.wrapping_add(0x5358_5043).max(1);
                }
                s
            } else {
                src_sig
            };
            dst_mbr[440..444].copy_from_slice(&sig.to_le_bytes());

            for (slot, t) in plan.transfers.iter().enumerate().take(4) {
                let off = 446 + slot * 16;
                let first_lba = (t.dst_start_bytes / dst_lss_u64) as u32;
                let count = (t.dst_size_bytes / dst_lss_u64) as u32;
                dst_mbr[off] = if t.source.bootable { 0x80 } else { 0x00 };
                dst_mbr[off + 1] = 0xFE;
                dst_mbr[off + 2] = 0xFF;
                dst_mbr[off + 3] = 0xFF;
                dst_mbr[off + 4] = parse_mbr_type_byte(&t.source.type_id);
                dst_mbr[off + 5] = 0xFE;
                dst_mbr[off + 6] = 0xFF;
                dst_mbr[off + 7] = 0xFF;
                dst_mbr[off + 8..off + 12].copy_from_slice(&first_lba.to_le_bytes());
                dst_mbr[off + 12..off + 16].copy_from_slice(&count.to_le_bytes());
            }
            dst_mbr[510] = 0x55;
            dst_mbr[511] = 0xAA;
            dst.write_at(0, &dst_mbr)?;
            dst.flush()?;
            analyze_partition_table(dst.as_ref())?
        }
        PartitionStyle::Uninitialized => unreachable!(),
    };

    let elapsed_secs = start_time.elapsed().as_secs_f64().max(0.0001);
    let avg_speed_mbps = (bytes_written as f64 / (1024.0 * 1024.0)) / elapsed_secs;

    on_progress(&SmartCloneProgress {
        bytes_processed: total_bytes,
        total_bytes,
        bytes_written,
        free_bytes_skipped,
        current_partition: "智慧克隆完成".to_string(),
        bad_sector_count: bad_sectors.len(),
        current_speed_mbps: 0.0,
        average_speed_mbps: avg_speed_mbps,
        eta_seconds: Some(0),
        phase: ClonePhase::Completed,
    });

    Ok(SmartCloneReport {
        effective_mode: plan.effective_mode,
        source_size: plan.source_size,
        target_size: plan.target_size,
        bytes_written,
        free_bytes_skipped,
        target_disk_id: updated_table.disk_signature_or_guid,
        expanded_ntfs_partitions,
        bad_sectors,
        elapsed_secs,
        avg_speed_mbps,
        warnings: plan.warnings,
    })
}
