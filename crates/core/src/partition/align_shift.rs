//! M4 離線無損 4K / 1MiB 對齊平移引擎（Write-Ahead Logging 斷電保護日誌 + 中斷續傳 +
//! NTFS / FAT32 `HiddenSectors` 自動同步 + 分割表回溯保護）。

use super::alignment::{ALIGN_1MIB_BYTES, ALIGN_4K_BYTES};
use super::writer::{
    capture_partition_backup, gpt_layout_bounds, parse_guid_to_le_bytes,
    read_existing_gpt_entry_specs, write_gpt_table, PartitionBackup,
};
use super::{analyze_partition_table, PartitionCategory, PartitionInfo, PartitionStyle};
use crate::disk::BlockDevice;
use crate::engine::AlignedBuffer;
use crate::error::CloneError;
use crate::fs::{detect_fs_kind, FsDetectedKind};
use crate::text_zhtw::format_bytes_human;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use xxhash_rust::xxh3::xxh3_64;

/// 分割區安全平移方向（決定分塊搬移順序以保證未讀資料永不被覆蓋）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShiftDirection {
    /// 往磁碟前方（低 LBA）平移：必須從最前面區塊依序往後搬移
    LeftForward,
    /// 往磁碟後方（高 LBA）平移：必須從最後面區塊依序往前搬移
    RightBackward,
}

impl ShiftDirection {
    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::LeftForward => "向左（低 LBA）前向平移",
            Self::RightBackward => "向右（高 LBA）反向平移",
        }
    }
}

/// 離線無損 4K 對齊平移參數。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignShiftOptions {
    /// 指定目標分割區序號（1 起算）；若為 `None` 則自動選取第一個未 4K 對齊之分割區
    pub partition_index: Option<u32>,
    /// 優先嘗試對齊至 1 MiB 邊界（空間不足時自動降級為 4 KiB 邊界）
    pub prefer_1mib: bool,
    /// 單次搬移區塊大小（預設 4 MiB，自動對齊 4 KiB）
    pub block_size: usize,
    /// WAL 斷電保護日誌檔路徑（預設寫入 `%TEMP%\sxpc-align-<timestamp>.journal.json`）
    pub journal_path: Option<PathBuf>,
}

impl Default for AlignShiftOptions {
    fn default() -> Self {
        Self {
            partition_index: None,
            prefer_1mib: false,
            block_size: 4 * 1024 * 1024,
            journal_path: None,
        }
    }
}

/// 4K 對齊平移前置規劃結果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignShiftPlan {
    pub style: PartitionStyle,
    pub partition: PartitionInfo,
    pub fs_kind: FsDetectedKind,
    pub old_start_bytes: u64,
    pub new_start_bytes: u64,
    pub size_bytes: u64,
    pub delta_bytes: i64,
    pub direction: ShiftDirection,
    pub block_size: u64,
    pub total_blocks: u64,
    pub eligible: bool,
    pub already_aligned: bool,
    pub warnings: Vec<String>,
    pub blocking_reasons: Vec<String>,
}

/// WAL 日誌執行階段狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JournalStatus {
    InProgress,
    ApplyingPartitionTable,
    Completed,
}

/// 斷電保護 WAL Checkpoint 日誌格式。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignShiftJournal {
    pub version: u32,
    pub disk_size_bytes: u64,
    pub logical_sector_size: u32,
    pub style: PartitionStyle,
    pub partition_index: u32,
    pub fs_kind: FsDetectedKind,
    pub old_start_bytes: u64,
    pub new_start_bytes: u64,
    pub size_bytes: u64,
    pub direction: ShiftDirection,
    pub block_size: u64,
    pub total_blocks: u64,
    pub completed_blocks: u64,
    pub staged_block_index: Option<u64>,
    pub staged_block_xxh3: Option<u64>,
    pub staging_file: PathBuf,
    pub pt_backup: PartitionBackup,
    pub status: JournalStatus,
}

/// 平移即時進度回報。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignShiftProgress {
    pub completed_blocks: u64,
    pub total_blocks: u64,
    pub bytes_moved: u64,
    pub total_bytes: u64,
    pub speed_mbps: f64,
}

/// 平移完成報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlignShiftReport {
    pub partition_index: u32,
    pub old_start_bytes: u64,
    pub new_start_bytes: u64,
    pub size_bytes: u64,
    pub direction: ShiftDirection,
    pub hidden_sectors_updated: bool,
    pub resumed_from_block: u64,
    pub journal_path: PathBuf,
    pub elapsed_secs: f64,
    pub avg_speed_mbps: f64,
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

fn default_journal_path(part_idx: u32) -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    std::env::temp_dir().join(format!("sxpc-align-p{}-{}.journal.json", part_idx, ts))
}

fn staging_path_for(journal_path: &Path) -> PathBuf {
    let mut s = journal_path.as_os_str().to_os_string();
    s.push(".stage");
    PathBuf::from(s)
}

fn save_journal_atomic(path: &Path, journal: &AlignShiftJournal) -> Result<(), CloneError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let json = serde_json::to_string_pretty(journal)
        .map_err(|e| CloneError::PartitionTableError(format!("序列化 WAL 日誌失敗：{}", e)))?;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp_path = PathBuf::from(tmp_name);
    {
        let mut f = File::create(&tmp_path)
            .map_err(|e| CloneError::io(format!("建立暫存 WAL 日誌 {}", tmp_path.display()), e))?;
        f.write_all(json.as_bytes())
            .map_err(|e| CloneError::io("寫入暫存 WAL 日誌", e))?;
        f.sync_all()
            .map_err(|e| CloneError::io("同步暫存 WAL 日誌", e))?;
    }
    fs::rename(&tmp_path, path)
        .map_err(|e| CloneError::io(format!("原子更新 WAL 日誌 {}", path.display()), e))?;
    Ok(())
}

fn write_staging_file(path: &Path, data: &[u8]) -> Result<(), CloneError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let mut f = File::create(path)
        .map_err(|e| CloneError::io(format!("建立 WAL 暫存區塊 {}", path.display()), e))?;
    f.write_all(data)
        .map_err(|e| CloneError::io("寫入 WAL 暫存區塊", e))?;
    f.sync_all()
        .map_err(|e| CloneError::io("同步 WAL 暫存區塊", e))?;
    Ok(())
}

/// 計算指定區塊索引於平移方向下的 `(src_off, dst_off, len)`（保證絕不覆寫未讀取資料）。
pub fn block_offsets(
    old_start: u64,
    new_start: u64,
    size: u64,
    block_size: u64,
    direction: ShiftDirection,
    block_idx: u64,
) -> (u64, u64, usize) {
    let rel: u64;
    let len: u64;
    match direction {
        ShiftDirection::LeftForward => {
            rel = block_idx.saturating_mul(block_size);
            len = size.saturating_sub(rel).min(block_size);
        }
        ShiftDirection::RightBackward => {
            let end_rel = size.saturating_sub(block_idx.saturating_mul(block_size));
            len = end_rel.min(block_size);
            rel = end_rel.saturating_sub(len);
        }
    }
    (old_start + rel, new_start + rel, len as usize)
}

/// 規劃離線無損 4K / 1MiB 對齊平移方案並驗證前後鄰近分割區空間。
pub fn plan_align_shift(
    dev: &dyn BlockDevice,
    opts: &AlignShiftOptions,
) -> Result<AlignShiftPlan, CloneError> {
    let table = analyze_partition_table(dev)?;
    let lss = dev.logical_sector_size().max(512) as u64;
    let block_size = (opts.block_size.max(4096).div_ceil(4096) * 4096) as u64;
    let mut warnings = Vec::new();
    let mut blocking_reasons = Vec::new();

    if matches!(table.style, PartitionStyle::Uninitialized) {
        return Err(CloneError::PartitionTableError(
            "磁碟尚未初始化，無法規劃 4K 對齊平移。".to_string(),
        ));
    }

    let mut non_ext: Vec<PartitionInfo> = table
        .partitions
        .iter()
        .filter(|p| !matches!(p.category, PartitionCategory::Extended) && p.size_bytes > 0)
        .cloned()
        .collect();
    non_ext.sort_by_key(|p| p.start_bytes);

    if non_ext.is_empty() {
        return Err(CloneError::PartitionTableError(
            "磁碟上沒有可平移的有效分割區。".to_string(),
        ));
    }

    let target_pos = if let Some(req_idx) = opts.partition_index {
        non_ext
            .iter()
            .position(|p| p.index == req_idx)
            .ok_or_else(|| CloneError::InvalidParameter(format!("找不到分割區 #{}。", req_idx)))?
    } else {
        non_ext
            .iter()
            .position(|p| {
                !matches!(p.category, PartitionCategory::Msr) && !p.alignment.is_aligned()
            })
            .unwrap_or(0)
    };

    let target = non_ext[target_pos].clone();
    let fs_kind = detect_fs_kind(dev, target.start_bytes);
    let old_start = target.start_bytes;
    let size = target.size_bytes;

    if matches!(table.style, PartitionStyle::Mbr) && target.is_logical {
        blocking_reasons.push(
            "目標為 MBR 延伸/邏輯分割區（EBR 鏈結）。為避免破壞邏輯鏈結，請先使用「MBR↔GPT 無損轉換」轉為 GPT 後再進行 4K 對齊平移。"
                .to_string(),
        );
    }

    // 若已符合目標對齊條件則不需搬移
    let optimal_ok = !opts.prefer_1mib || target.start_bytes.is_multiple_of(ALIGN_1MIB_BYTES);
    if target.alignment.is_aligned() && optimal_ok {
        return Ok(AlignShiftPlan {
            style: table.style,
            partition: target,
            fs_kind,
            old_start_bytes: old_start,
            new_start_bytes: old_start,
            size_bytes: size,
            delta_bytes: 0,
            direction: ShiftDirection::LeftForward,
            block_size,
            total_blocks: 0,
            eligible: true,
            already_aligned: true,
            warnings,
            blocking_reasons,
        });
    }

    let disk_total_lbas = dev.size_bytes() / lss;
    let (usable_start, usable_end) = match table.style {
        PartitionStyle::Gpt => {
            let (_, first_u, last_u, _) = gpt_layout_bounds(disk_total_lbas, lss)?;
            (align_up(first_u * lss, ALIGN_4K_BYTES), (last_u + 1) * lss)
        }
        PartitionStyle::Mbr => {
            let max_mbr = (u32::MAX as u64).saturating_mul(lss);
            (ALIGN_4K_BYTES.max(lss), dev.size_bytes().min(max_mbr))
        }
        PartitionStyle::Uninitialized => unreachable!(),
    };

    let prev_end = if target_pos > 0 {
        non_ext[target_pos - 1]
            .start_bytes
            .saturating_add(non_ext[target_pos - 1].size_bytes)
    } else {
        usable_start
    };
    let next_start = if target_pos + 1 < non_ext.len() {
        non_ext[target_pos + 1].start_bytes
    } else {
        usable_end
    };

    let try_align = |align: u64| -> Option<(u64, ShiftDirection)> {
        let mut candidates = Vec::new();
        let left = align_down(old_start, align);
        if left != old_start && left >= prev_end && left.saturating_add(size) <= next_start {
            candidates.push((left, ShiftDirection::LeftForward, old_start - left));
        }
        let right = align_up(old_start, align);
        if right != old_start && right >= prev_end && right.saturating_add(size) <= next_start {
            candidates.push((right, ShiftDirection::RightBackward, right - old_start));
        }
        candidates.sort_by_key(|&(_, _, dist)| dist);
        candidates.first().map(|&(pos, dir, _)| (pos, dir))
    };

    let chosen = if opts.prefer_1mib {
        try_align(ALIGN_1MIB_BYTES).or_else(|| {
            let fallback = try_align(ALIGN_4K_BYTES);
            if fallback.is_some() {
                warnings.push(
                    "相鄰空間不足以對齊至 1 MiB 邊界，已自動改用 4 KiB 邊界對齊。".to_string(),
                );
            }
            fallback
        })
    } else {
        try_align(ALIGN_4K_BYTES)
    };

    let (new_start, direction) = match chosen {
        Some((ns, dir)) => (ns, dir),
        None => {
            blocking_reasons.push(format!(
                "分割區 #{}（{}）前後相鄰可用空間不足（前界 {} / 後界 {}），無法安全平移至 4K 對齊邊界；請先使用「智慧克隆」或縮小鄰近分割區。",
                target.index,
                format_bytes_human(size),
                format_bytes_human(prev_end),
                format_bytes_human(next_start)
            ));
            (old_start, ShiftDirection::LeftForward)
        }
    };

    if matches!(fs_kind, FsDetectedKind::Unknown | FsDetectedKind::ExFat) {
        warnings.push(format!(
            "分割區檔案系統為 {}，平移完成後將不會修改 BPB HiddenSectors（僅更新分割表起始 LBA）。",
            fs_kind.label_zh()
        ));
    }
    let delta_bytes = (new_start as i128 - old_start as i128) as i64;
    let total_blocks = size.div_ceil(block_size);

    Ok(AlignShiftPlan {
        style: table.style,
        partition: target,
        fs_kind,
        old_start_bytes: old_start,
        new_start_bytes: new_start,
        size_bytes: size,
        delta_bytes,
        direction,
        block_size,
        total_blocks,
        eligible: blocking_reasons.is_empty(),
        already_aligned: false,
        warnings,
        blocking_reasons,
    })
}

fn update_partition_table_start(
    dev: &dyn BlockDevice,
    style: PartitionStyle,
    old_start_bytes: u64,
    new_start_bytes: u64,
    size_bytes: u64,
) -> Result<(), CloneError> {
    let lss = dev.logical_sector_size().max(512) as u64;
    let old_lba = old_start_bytes / lss;
    let new_lba = new_start_bytes / lss;
    let count_lba = size_bytes / lss;

    match style {
        PartitionStyle::Gpt => {
            let mut hdr = vec![0u8; lss as usize];
            dev.read_at(lss, &mut hdr)?;
            let table = analyze_partition_table(dev)?;
            let disk_guid = parse_guid_to_le_bytes(&table.disk_signature_or_guid)?;
            let mut specs = read_existing_gpt_entry_specs(dev, lss)?;
            let new_last_lba = new_lba + count_lba.saturating_sub(1);
            if let Some(entry) = specs.iter_mut().find(|s| s.first_lba == old_lba) {
                entry.first_lba = new_lba;
                entry.last_lba = new_last_lba;
                write_gpt_table(dev, disk_guid, &specs)?;
                return Ok(());
            }
            if specs
                .iter()
                .any(|s| s.first_lba == new_lba && s.last_lba == new_last_lba)
            {
                return Ok(());
            }
            Err(CloneError::PartitionTableError(format!(
                "在 GPT 表中找不到原起始 LBA {} 之分割區。",
                old_lba
            )))
        }
        PartitionStyle::Mbr => {
            if new_lba > u32::MAX as u64 {
                return Err(CloneError::SafetyBlocked(
                    "新起始 LBA 超出 MBR 32 位元上限。".to_string(),
                ));
            }
            let mut mbr = vec![0u8; lss as usize];
            dev.read_at(0, &mut mbr)?;
            let mut updated = false;
            let mut already_new = false;
            for slot in 0..4 {
                let off = 446 + slot * 16;
                if mbr[off + 4] == 0 {
                    continue;
                }
                let start_lba =
                    u32::from_le_bytes(mbr[off + 8..off + 12].try_into().unwrap()) as u64;
                if start_lba == old_lba {
                    mbr[off + 8..off + 12].copy_from_slice(&(new_lba as u32).to_le_bytes());
                    updated = true;
                    break;
                } else if start_lba == new_lba {
                    already_new = true;
                }
            }
            if !updated {
                if already_new {
                    return Ok(());
                }
                return Err(CloneError::PartitionTableError(format!(
                    "在 MBR 表中找不到原起始 LBA {} 之分割區槽位。",
                    old_lba
                )));
            }
            dev.write_at(0, &mbr)?;
            dev.flush()?;
            Ok(())
        }
        PartitionStyle::Uninitialized => Err(CloneError::PartitionTableError(
            "未初始化磁碟無法更新分割表。".to_string(),
        )),
    }
}

fn update_fs_hidden_sectors(
    dev: &dyn BlockDevice,
    new_start_bytes: u64,
    size_bytes: u64,
    fs_kind: FsDetectedKind,
) -> Result<bool, CloneError> {
    let lss = dev.logical_sector_size().max(512) as usize;
    let mut boot = vec![0u8; lss.max(512)];
    dev.read_at(new_start_bytes, &mut boot)?;

    match fs_kind {
        FsDetectedKind::Ntfs if &boot[3..11] == b"NTFS    " => {
            let bps = u16::from_le_bytes([boot[11], boot[12]]) as u64;
            if bps == 0 || !new_start_bytes.is_multiple_of(bps) {
                return Ok(false);
            }
            let hidden = (new_start_bytes / bps).min(u32::MAX as u64) as u32;
            boot[28..32].copy_from_slice(&hidden.to_le_bytes());
            dev.write_at(new_start_bytes, &boot)?;
            if size_bytes >= bps {
                dev.write_at(new_start_bytes + size_bytes - bps, &boot[..bps as usize])?;
            }
            dev.flush()?;
            Ok(true)
        }
        FsDetectedKind::Fat32 if &boot[82..90] == b"FAT32   " => {
            let bps = u16::from_le_bytes([boot[11], boot[12]]) as u64;
            if bps == 0 || !new_start_bytes.is_multiple_of(bps) {
                return Ok(false);
            }
            let hidden = (new_start_bytes / bps).min(u32::MAX as u64) as u32;
            let bk_sec = match u16::from_le_bytes([boot[50], boot[51]]) as u64 {
                0 => 6,
                v => v,
            };
            boot[28..32].copy_from_slice(&hidden.to_le_bytes());
            dev.write_at(new_start_bytes, &boot)?;
            if bk_sec.saturating_mul(bps).saturating_add(bps) <= size_bytes {
                dev.write_at(new_start_bytes + bk_sec * bps, &boot[..bps as usize])?;
            }
            dev.flush()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn run_journal_to_completion<F>(
    dev: &dyn BlockDevice,
    journal_path: &Path,
    mut journal: AlignShiftJournal,
    resumed_from_block: u64,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<AlignShiftReport, CloneError>
where
    F: FnMut(&AlignShiftProgress),
{
    let start_time = Instant::now();
    let mut buf = AlignedBuffer::new(journal.block_size as usize);

    // 1. 優先回放尚未寫入完成之暫存 WAL 區塊（斷電恢復保證）
    if let (Some(bi), Some(expected_hash)) = (journal.staged_block_index, journal.staged_block_xxh3)
    {
        if journal.staging_file.exists() {
            let staged = fs::read(&journal.staging_file).map_err(|e| {
                CloneError::io(
                    format!("讀取 WAL 暫存檔 {}", journal.staging_file.display()),
                    e,
                )
            })?;
            let actual_hash = xxh3_64(&staged);
            if actual_hash != expected_hash {
                return Err(CloneError::VerificationMismatch {
                    expected: expected_hash,
                    actual: actual_hash,
                });
            }
            let (_src_off, dst_off, expected_len) = block_offsets(
                journal.old_start_bytes,
                journal.new_start_bytes,
                journal.size_bytes,
                journal.block_size,
                journal.direction,
                bi,
            );
            if staged.len() != expected_len {
                return Err(CloneError::PartitionTableError(
                    "WAL 暫存區塊長度與規劃不符，拒絕續傳。".to_string(),
                ));
            }
            buf[..expected_len].copy_from_slice(&staged);
            dev.write_at(dst_off, &buf[..expected_len])?;
            dev.flush()?;
            journal.completed_blocks = bi + 1;
            journal.staged_block_index = None;
            journal.staged_block_xxh3 = None;
            save_journal_atomic(journal_path, &journal)?;
        } else {
            return Err(CloneError::PartitionTableError(format!(
                "WAL 日誌紀錄區塊 #{} 已暫存但找不到暫存檔 {}。",
                bi,
                journal.staging_file.display()
            )));
        }
    }

    // 2. 搬移剩餘區塊（先寫 staging + 原子更新 WAL，再覆寫目標位置並 flush）
    if matches!(journal.status, JournalStatus::InProgress) {
        let mut bytes_moved = journal
            .completed_blocks
            .saturating_mul(journal.block_size)
            .min(journal.size_bytes);
        for bi in journal.completed_blocks..journal.total_blocks {
            if cancel.load(Ordering::Relaxed) {
                return Err(CloneError::Cancelled);
            }
            let (src_off, dst_off, len) = block_offsets(
                journal.old_start_bytes,
                journal.new_start_bytes,
                journal.size_bytes,
                journal.block_size,
                journal.direction,
                bi,
            );
            let n = dev.read_at(src_off, &mut buf[..len])?;
            if n != len {
                return Err(CloneError::InvalidParameter(format!(
                    "平移讀取區塊 #{} 長度不足（預期 {}，實得 {}）。",
                    bi, len, n
                )));
            }
            let hash = xxh3_64(&buf[..len]);
            write_staging_file(&journal.staging_file, &buf[..len])?;
            journal.staged_block_index = Some(bi);
            journal.staged_block_xxh3 = Some(hash);
            save_journal_atomic(journal_path, &journal)?;

            dev.write_at(dst_off, &buf[..len])?;
            dev.flush()?;

            journal.completed_blocks = bi + 1;
            journal.staged_block_index = None;
            journal.staged_block_xxh3 = None;
            save_journal_atomic(journal_path, &journal)?;

            bytes_moved = bytes_moved
                .saturating_add(len as u64)
                .min(journal.size_bytes);
            let elapsed = start_time.elapsed().as_secs_f64().max(0.001);
            let speed_mbps = (bytes_moved as f64 / (1024.0 * 1024.0)) / elapsed;
            on_progress(&AlignShiftProgress {
                completed_blocks: journal.completed_blocks,
                total_blocks: journal.total_blocks,
                bytes_moved,
                total_bytes: journal.size_bytes,
                speed_mbps,
            });
        }
        journal.status = JournalStatus::ApplyingPartitionTable;
        save_journal_atomic(journal_path, &journal)?;
    }

    // 3. 更新分割表起始 LBA 與檔案系統 HiddenSectors
    let mut hidden_updated = false;
    if matches!(journal.status, JournalStatus::ApplyingPartitionTable) {
        update_partition_table_start(
            dev,
            journal.style,
            journal.old_start_bytes,
            journal.new_start_bytes,
            journal.size_bytes,
        )?;
        hidden_updated = update_fs_hidden_sectors(
            dev,
            journal.new_start_bytes,
            journal.size_bytes,
            journal.fs_kind,
        )?;

        let verify = analyze_partition_table(dev)?;
        let ok_aligned = verify
            .partitions
            .iter()
            .any(|p| p.start_bytes == journal.new_start_bytes && p.alignment.is_aligned());
        if !ok_aligned {
            return Err(CloneError::PartitionTableError(
                "4K 平移寫入後重新驗證分割表未發現對齊項目，請使用回溯備份檢查。".to_string(),
            ));
        }

        journal.status = JournalStatus::Completed;
        save_journal_atomic(journal_path, &journal)?;
        let _ = fs::remove_file(&journal.staging_file);
    }

    let elapsed_secs = start_time.elapsed().as_secs_f64().max(0.0001);
    let avg_speed_mbps = (journal.size_bytes as f64 / (1024.0 * 1024.0)) / elapsed_secs;
    Ok(AlignShiftReport {
        partition_index: journal.partition_index,
        old_start_bytes: journal.old_start_bytes,
        new_start_bytes: journal.new_start_bytes,
        size_bytes: journal.size_bytes,
        direction: journal.direction,
        hidden_sectors_updated: hidden_updated,
        resumed_from_block,
        journal_path: journal_path.to_path_buf(),
        elapsed_secs,
        avg_speed_mbps,
    })
}

/// 執行帶斷電保護 WAL 日誌的離線無損 4K 對齊平移。
pub fn execute_align_shift<F>(
    dev: &dyn BlockDevice,
    opts: &AlignShiftOptions,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<AlignShiftReport, CloneError>
where
    F: FnMut(&AlignShiftProgress),
{
    let plan = plan_align_shift(dev, opts)?;
    if !plan.eligible {
        return Err(CloneError::SafetyBlocked(plan.blocking_reasons.join("\n")));
    }
    let journal_path = opts
        .journal_path
        .clone()
        .unwrap_or_else(|| default_journal_path(plan.partition.index));
    if plan.already_aligned {
        return Ok(AlignShiftReport {
            partition_index: plan.partition.index,
            old_start_bytes: plan.old_start_bytes,
            new_start_bytes: plan.new_start_bytes,
            size_bytes: plan.size_bytes,
            direction: plan.direction,
            hidden_sectors_updated: false,
            resumed_from_block: 0,
            journal_path,
            elapsed_secs: 0.0,
            avg_speed_mbps: 0.0,
        });
    }

    let pt_backup = capture_partition_backup(dev)?;
    let staging_file = staging_path_for(&journal_path);
    let journal = AlignShiftJournal {
        version: 1,
        disk_size_bytes: dev.size_bytes(),
        logical_sector_size: dev.logical_sector_size().max(512),
        style: plan.style,
        partition_index: plan.partition.index,
        fs_kind: plan.fs_kind,
        old_start_bytes: plan.old_start_bytes,
        new_start_bytes: plan.new_start_bytes,
        size_bytes: plan.size_bytes,
        direction: plan.direction,
        block_size: plan.block_size,
        total_blocks: plan.total_blocks,
        completed_blocks: 0,
        staged_block_index: None,
        staged_block_xxh3: None,
        staging_file,
        pt_backup,
        status: JournalStatus::InProgress,
    };
    save_journal_atomic(&journal_path, &journal)?;

    run_journal_to_completion(dev, &journal_path, journal, 0, cancel, on_progress)
}

/// 由 WAL 斷電保護日誌續傳未完成之 4K 對齊平移作業（會先校驗 `xxh3` 暫存區塊再繼續）。
pub fn resume_align_shift_from_journal<F>(
    dev: &dyn BlockDevice,
    journal_path: &Path,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<AlignShiftReport, CloneError>
where
    F: FnMut(&AlignShiftProgress),
{
    let text = fs::read_to_string(journal_path)
        .map_err(|e| CloneError::io(format!("讀取 WAL 日誌 {}", journal_path.display()), e))?;
    let journal: AlignShiftJournal = serde_json::from_str(&text)
        .map_err(|e| CloneError::PartitionTableError(format!("解析 WAL 日誌失敗：{}", e)))?;

    if journal.disk_size_bytes != dev.size_bytes() {
        return Err(CloneError::SafetyBlocked(format!(
            "WAL 日誌紀錄的磁碟容量（{} B）與目前裝置（{} B）不符，已拒絕續傳。",
            journal.disk_size_bytes,
            dev.size_bytes()
        )));
    }
    if journal.logical_sector_size != dev.logical_sector_size().max(512) {
        return Err(CloneError::SafetyBlocked(
            "WAL 日誌紀錄的邏輯磁區大小與目前裝置不符，已拒絕續傳。".to_string(),
        ));
    }

    let resumed_from = journal.completed_blocks;
    if matches!(journal.status, JournalStatus::Completed) {
        return Ok(AlignShiftReport {
            partition_index: journal.partition_index,
            old_start_bytes: journal.old_start_bytes,
            new_start_bytes: journal.new_start_bytes,
            size_bytes: journal.size_bytes,
            direction: journal.direction,
            hidden_sectors_updated: false,
            resumed_from_block: resumed_from,
            journal_path: journal_path.to_path_buf(),
            elapsed_secs: 0.0,
            avg_speed_mbps: 0.0,
        });
    }

    run_journal_to_completion(
        dev,
        journal_path,
        journal,
        resumed_from,
        cancel,
        on_progress,
    )
}
