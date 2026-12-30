//! 純 Rust FAT32 格式化引擎（突破 Windows 內建 32 GiB 上限，支援 33 MiB – 2 TiB 並強制 4K 資料區對齊）。

use crate::disk::BlockDevice;
use crate::engine::AlignedBuffer;
use crate::error::CloneError;
use crate::partition::alignment::ALIGN_4K_BYTES;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Microsoft FAT32 規範要求最小叢集數。
pub const FAT32_MIN_CLUSTERS: u32 = 65_525;
/// Microsoft FAT32 規範有效最大叢集數。
pub const FAT32_MAX_CLUSTERS: u32 = 0x0FFF_FFF4;
/// FAT32 最大分割區容量（以 512B 磁區 × u32 計算，約 2 TiB）。
pub const FAT32_MAX_BYTES_512: u64 = 2 * 1024 * 1024 * 1024 * 1024;

/// FAT32 格式化參數。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fat32FormatOptions {
    /// 磁碟區標籤（最多 11 個 ASCII 字元；含中文時 BPB 會安全保留 `NO NAME` 或建議搭配 NTFS/exFAT）
    pub volume_label: String,
    /// 自訂叢集大小（位元組；`None` 代表依容量自動選擇 4K/8K/16K/32K）
    pub cluster_size_bytes: Option<u32>,
}

impl Default for Fat32FormatOptions {
    fn default() -> Self {
        Self {
            volume_label: "SXPC_FAT32".to_string(),
            cluster_size_bytes: None,
        }
    }
}

/// FAT32 幾何佈局（可直接用於大容量單位測試而無須配置 2 TiB 空間）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fat32Layout {
    pub bytes_per_sector: u32,
    pub total_sectors: u64,
    pub reserved_sectors: u32,
    pub num_fats: u8,
    pub fat_size_sectors: u32,
    pub sectors_per_cluster: u8,
    pub cluster_size_bytes: u32,
    pub total_clusters: u32,
    pub data_start_sector: u64,
    pub data_is_4k_aligned: bool,
}

/// 格式化完成報表。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fat32FormatReport {
    pub start_bytes: u64,
    pub size_bytes: u64,
    pub layout: Fat32Layout,
    pub volume_serial: u32,
    pub volume_label_ascii: String,
    pub label_was_sanitized: bool,
}

fn default_cluster_size(size_bytes: u64) -> u32 {
    const GIB: u64 = 1024 * 1024 * 1024;
    if size_bytes <= 8 * GIB {
        4096
    } else if size_bytes <= 16 * GIB {
        8192
    } else if size_bytes <= 32 * GIB {
        16384
    } else {
        32768
    }
}

/// 計算符合 Microsoft FAT32 規範且資料區 4K 對齊之完整佈局。
pub fn compute_fat32_layout(
    start_bytes: u64,
    size_bytes: u64,
    logical_sector_size: u32,
    requested_cluster_bytes: Option<u32>,
) -> Result<Fat32Layout, CloneError> {
    let bps = logical_sector_size.max(512) as u64;
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return Err(CloneError::InvalidParameter(format!(
            "不支援的邏輯磁區大小：{} B",
            bps
        )));
    }
    if !size_bytes.is_multiple_of(bps) {
        return Err(CloneError::InvalidParameter(
            "FAT32 分割區容量必須為邏輯磁區大小之整數倍。".to_string(),
        ));
    }

    let total_sectors = size_bytes / bps;
    if total_sectors > u32::MAX as u64 {
        return Err(CloneError::InvalidParameter(format!(
            "FAT32 總磁區數（{}）超出 32 位元上限（512B 磁區最大約 2 TiB）。",
            total_sectors
        )));
    }

    let start_cluster = requested_cluster_bytes
        .unwrap_or_else(|| default_cluster_size(size_bytes))
        .clamp(bps as u32, 65536);

    // 若預設叢集過大導致叢集數 < 65525，自動減半嘗試直到符合 FAT32 規範
    let mut candidate_bytes = start_cluster.next_power_of_two().min(65536);
    while candidate_bytes >= bps as u32 {
        let spc = (candidate_bytes as u64) / bps;
        if (1..=128).contains(&spc) && spc.is_power_of_two() {
            if let Some(layout) = try_layout(start_bytes, bps, total_sectors, spc as u8) {
                return Ok(layout);
            }
        }
        if candidate_bytes <= bps as u32 {
            break;
        }
        candidate_bytes /= 2;
    }

    Err(CloneError::InvalidParameter(
        "分割區容量過小，無法滿足 FAT32 規範（至少需 65,525 個叢集，約 33 MiB 以上）。".to_string(),
    ))
}

fn try_layout(start_bytes: u64, bps: u64, total_sectors: u64, spc: u8) -> Option<Fat32Layout> {
    let spc_u64 = spc as u64;
    let base_reserved: u64 = if bps >= 4096 { 8 } else { 32 };
    let num_fats: u64 = 2;

    // 4K 對齊所需的磁區倍數
    let align_bytes = ALIGN_4K_BYTES.max(bps);
    let align_sectors = align_bytes / bps;
    let start_mod = (start_bytes / bps) % align_sectors;

    let mut reserved = base_reserved;
    let mut fat_size = 1u64;
    for _ in 0..16 {
        let data_sectors = total_sectors.checked_sub(reserved + num_fats * fat_size)?;
        let clusters = data_sectors / spc_u64;
        if clusters == 0 {
            return None;
        }
        let needed_fat_bytes = (clusters + 2) * 4;
        let next_fat_size = needed_fat_bytes.div_ceil(bps);

        // 調整 reserved 使 (start_sector + reserved + 2 * next_fat_size) 對齊 4 KiB
        let unaligned_data_start = start_mod + reserved + num_fats * next_fat_size;
        let pad = (align_sectors - (unaligned_data_start % align_sectors)) % align_sectors;
        let next_reserved = reserved + pad;

        if next_fat_size == fat_size && next_reserved == reserved {
            break;
        }
        fat_size = next_fat_size;
        reserved = next_reserved;
    }

    if reserved > u16::MAX as u64 || fat_size > u32::MAX as u64 {
        return None;
    }

    let data_start_sector = reserved + num_fats * fat_size;
    let data_sectors = total_sectors.checked_sub(data_start_sector)?;
    let total_clusters = data_sectors / spc_u64;

    if total_clusters < FAT32_MIN_CLUSTERS as u64 || total_clusters > FAT32_MAX_CLUSTERS as u64 {
        return None;
    }
    if fat_size * bps < (total_clusters + 2) * 4 {
        return None;
    }

    let abs_data_offset = start_bytes.saturating_add(data_start_sector * bps);
    Some(Fat32Layout {
        bytes_per_sector: bps as u32,
        total_sectors,
        reserved_sectors: reserved as u32,
        num_fats: num_fats as u8,
        fat_size_sectors: fat_size as u32,
        sectors_per_cluster: spc,
        cluster_size_bytes: (spc_u64 * bps) as u32,
        total_clusters: total_clusters as u32,
        data_start_sector,
        data_is_4k_aligned: abs_data_offset.is_multiple_of(ALIGN_4K_BYTES),
    })
}

fn sanitize_fat32_label(raw: &str) -> ([u8; 11], String, bool) {
    let mut out = [b' '; 11];
    let mut idx = 0usize;
    let mut sanitized = false;
    for ch in raw.trim().chars() {
        if idx >= 11 {
            sanitized = true;
            break;
        }
        if ch.is_ascii()
            && !matches!(
                ch,
                '*' | '?'
                    | '/'
                    | '\\'
                    | '|'
                    | '.'
                    | ','
                    | ';'
                    | ':'
                    | '+'
                    | '='
                    | '['
                    | ']'
                    | '<'
                    | '>'
                    | '"'
            )
            && !ch.is_ascii_control()
        {
            out[idx] = ch.to_ascii_uppercase() as u8;
            idx += 1;
        } else {
            sanitized = true;
        }
    }
    if idx == 0 {
        return (
            *b"NO NAME    ",
            "NO NAME".to_string(),
            !raw.trim().is_empty() || sanitized,
        );
    }
    let s = String::from_utf8_lossy(&out[..idx]).trim_end().to_string();
    (out, s, sanitized)
}

fn write_zero_range(dev: &dyn BlockDevice, start_offset: u64, len: u64) -> Result<(), CloneError> {
    const CHUNK: usize = 4 * 1024 * 1024;
    let buf_len = len.min(CHUNK as u64) as usize;
    let zero_buf = AlignedBuffer::new(buf_len);
    let mut off = 0u64;
    while off < len {
        let step = (len - off).min(zero_buf.capacity() as u64) as usize;
        dev.write_at(start_offset + off, &zero_buf[..step])?;
        off += step as u64;
    }
    Ok(())
}

/// 以純 Rust FAT32 引擎格式化指定磁碟偏移區間（突破 Windows 32 GiB 限制）。
pub fn format_fat32(
    dev: &dyn BlockDevice,
    start_bytes: u64,
    size_bytes: u64,
    opts: &Fat32FormatOptions,
) -> Result<Fat32FormatReport, CloneError> {
    if start_bytes.saturating_add(size_bytes) > dev.size_bytes() {
        return Err(CloneError::InvalidParameter(
            "格式化區間超出磁碟總容量。".to_string(),
        ));
    }

    let layout = compute_fat32_layout(
        start_bytes,
        size_bytes,
        dev.logical_sector_size().max(512),
        opts.cluster_size_bytes,
    )?;
    let bps = layout.bytes_per_sector as usize;
    let bps_u64 = bps as u64;
    let hidden_sectors = (start_bytes / bps_u64).min(u32::MAX as u64) as u32;

    let vol_serial = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        ^ 0x5358_5043_u128) as u32;
    let (label_bytes, label_ascii, label_was_sanitized) = sanitize_fat32_label(&opts.volume_label);

    // 1. 建立 Boot Sector (LBA 0) 與 Backup Boot Sector (LBA 6)
    let mut boot = vec![0u8; bps];
    boot[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"SXPCFAT3");
    boot[11..13].copy_from_slice(&(layout.bytes_per_sector as u16).to_le_bytes());
    boot[13] = layout.sectors_per_cluster;
    boot[14..16].copy_from_slice(&(layout.reserved_sectors as u16).to_le_bytes());
    boot[16] = layout.num_fats;
    boot[17..19].copy_from_slice(&0u16.to_le_bytes()); // RootEntCnt = 0
    boot[19..21].copy_from_slice(&0u16.to_le_bytes()); // TotSec16 = 0
    boot[21] = 0xF8; // Fixed disk
    boot[22..24].copy_from_slice(&0u16.to_le_bytes()); // FATSz16 = 0
    boot[24..26].copy_from_slice(&63u16.to_le_bytes()); // SecPerTrk
    boot[26..28].copy_from_slice(&255u16.to_le_bytes()); // NumHeads
    boot[28..32].copy_from_slice(&hidden_sectors.to_le_bytes());
    boot[32..36].copy_from_slice(&(layout.total_sectors as u32).to_le_bytes());
    boot[36..40].copy_from_slice(&layout.fat_size_sectors.to_le_bytes());
    boot[40..42].copy_from_slice(&0u16.to_le_bytes()); // ExtFlags
    boot[42..44].copy_from_slice(&0u16.to_le_bytes()); // FSVer
    boot[44..48].copy_from_slice(&2u32.to_le_bytes()); // RootClus = 2
    boot[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo = 1
    boot[50..52].copy_from_slice(&6u16.to_le_bytes()); // BkBootSec = 6
    boot[64] = 0x80; // DrvNum
    boot[66] = 0x29; // BootSig
    boot[67..71].copy_from_slice(&vol_serial.to_le_bytes());
    boot[71..82].copy_from_slice(&label_bytes);
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;

    // 2. 建立 FSInfo Sector (LBA 1) 與 Backup FSInfo (LBA 7)
    let mut fsinfo = vec![0u8; bps];
    fsinfo[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes()); // "RRaA"
    fsinfo[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes()); // "rrAa"
    fsinfo[488..492].copy_from_slice(&(layout.total_clusters.saturating_sub(1)).to_le_bytes());
    fsinfo[492..496].copy_from_slice(&3u32.to_le_bytes()); // Next free cluster
    fsinfo[508..512].copy_from_slice(&[0x00, 0x00, 0x55, 0xAA]);

    // 3. 清除保留區並寫入主/備份 Boot & FSInfo
    let reserved_bytes = (layout.reserved_sectors as u64) * bps_u64;
    write_zero_range(dev, start_bytes, reserved_bytes)?;
    dev.write_at(start_bytes, &boot)?;
    dev.write_at(start_bytes + bps_u64, &fsinfo)?;
    dev.write_at(start_bytes + 6 * bps_u64, &boot)?;
    dev.write_at(start_bytes + 7 * bps_u64, &fsinfo)?;

    // 4. 清除 FAT1 + FAT2 並寫入前 3 筆預設 FAT 項目
    let fat_bytes = (layout.fat_size_sectors as u64) * bps_u64;
    let fat1_off = start_bytes + reserved_bytes;
    let fat2_off = fat1_off + fat_bytes;
    write_zero_range(dev, fat1_off, fat_bytes * 2)?;

    let mut fat_head = vec![0u8; bps];
    fat_head[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes()); // Media descriptor
    fat_head[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes()); // EOC
    fat_head[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes()); // Cluster 2 (Root Dir) EOC
    dev.write_at(fat1_off, &fat_head)?;
    dev.write_at(fat2_off, &fat_head)?;

    // 5. 清除根目錄叢集 (Cluster 2) 並寫入卷標項目
    let data_off = start_bytes + layout.data_start_sector * bps_u64;
    let root_bytes = layout.cluster_size_bytes as u64;
    write_zero_range(dev, data_off, root_bytes)?;

    if label_ascii != "NO NAME" {
        let mut root_sec = vec![0u8; bps];
        root_sec[0..11].copy_from_slice(&label_bytes);
        root_sec[11] = 0x08; // ATTR_VOLUME_ID
        dev.write_at(data_off, &root_sec)?;
    }

    dev.flush()?;

    Ok(Fat32FormatReport {
        start_bytes,
        size_bytes,
        layout,
        volume_serial: vol_serial,
        volume_label_ascii: label_ascii,
        label_was_sanitized,
    })
}

/// FAT32 分割區實際已使用空間與有效資料區間分析結果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fat32UsageInfo {
    pub bytes_per_sector: u32,
    pub cluster_size: u64,
    pub total_clusters: u32,
    pub used_clusters: u32,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub data_start_bytes: u64,
    pub last_used_byte_end: u64,
    pub used_extents: Vec<super::ntfs::ByteRange>,
}

/// 唯讀掃描 FAT32 FAT1 配置表，取得已使用空間與合併後的有效資料區間。
pub fn analyze_fat32_partition(
    dev: &dyn BlockDevice,
    part_start_bytes: u64,
    part_size_bytes: u64,
) -> Result<Fat32UsageInfo, CloneError> {
    let lss = dev.logical_sector_size().max(512) as usize;
    let mut boot = vec![0u8; lss.max(512)];
    dev.read_at(part_start_bytes, &mut boot)?;
    if &boot[82..90] != b"FAT32   " || boot[510] != 0x55 || boot[511] != 0xAA {
        return Err(CloneError::PartitionTableError(
            "分割區並非有效 FAT32 檔案系統。".to_string(),
        ));
    }

    let bps = u16::from_le_bytes([boot[11], boot[12]]) as u64;
    let spc = boot[13] as u64;
    let reserved = u16::from_le_bytes([boot[14], boot[15]]) as u64;
    let num_fats = boot[16] as u64;
    let total_sectors = u32::from_le_bytes(boot[32..36].try_into().unwrap()) as u64;
    let fat_size = u32::from_le_bytes(boot[36..40].try_into().unwrap()) as u64;
    if bps == 0 || spc == 0 || num_fats == 0 || fat_size == 0 {
        return Err(CloneError::PartitionTableError(
            "FAT32 BPB 參數無效。".to_string(),
        ));
    }

    let cluster_size = bps * spc;
    let data_start_sector = reserved + num_fats * fat_size;
    let data_start_bytes = data_start_sector * bps;
    let data_sectors = total_sectors.saturating_sub(data_start_sector);
    let total_clusters = (data_sectors / spc).min(FAT32_MAX_CLUSTERS as u64) as u32;

    let fat1_off = part_start_bytes + reserved * bps;
    let fat_read_len = ((total_clusters as u64 + 2) * 4)
        .min(fat_size * bps)
        .min(64 * 1024 * 1024) as usize;
    let mut fat = vec![0u8; fat_read_len];
    dev.read_at(fat1_off, &mut fat)?;

    let mut raw_ranges = vec![super::ntfs::ByteRange {
        offset: 0,
        len: data_start_bytes.min(part_size_bytes),
    }];
    let mut used_clusters = 0u32;
    let mut last_used_cluster = 2u32;
    let mut run_start: Option<u32> = None;

    for cluster in 2..(total_clusters + 2) {
        let entry_off = (cluster as usize) * 4;
        if entry_off + 4 > fat.len() {
            break;
        }
        let val = u32::from_le_bytes([
            fat[entry_off],
            fat[entry_off + 1],
            fat[entry_off + 2],
            fat[entry_off + 3],
        ]) & 0x0FFF_FFFF;
        if val != 0 {
            used_clusters += 1;
            last_used_cluster = cluster;
            if run_start.is_none() {
                run_start = Some(cluster);
            }
        } else if let Some(s) = run_start.take() {
            raw_ranges.push(super::ntfs::ByteRange {
                offset: data_start_bytes + ((s - 2) as u64) * cluster_size,
                len: ((cluster - s) as u64) * cluster_size,
            });
        }
    }
    if let Some(s) = run_start.take() {
        raw_ranges.push(super::ntfs::ByteRange {
            offset: data_start_bytes + ((s - 2) as u64) * cluster_size,
            len: ((total_clusters + 2 - s) as u64) * cluster_size,
        });
    }

    let coalesced =
        super::ntfs::coalesce_byte_ranges(raw_ranges, super::ntfs::DEFAULT_COALESCE_GAP_BYTES);
    let last_used_byte_end = (data_start_bytes
        + ((last_used_cluster.saturating_sub(1)) as u64) * cluster_size)
        .min(part_size_bytes);
    let used_bytes = data_start_bytes.saturating_add((used_clusters as u64) * cluster_size);

    Ok(Fat32UsageInfo {
        bytes_per_sector: bps as u32,
        cluster_size,
        total_clusters,
        used_clusters,
        total_bytes: total_sectors.saturating_mul(bps).min(part_size_bytes),
        used_bytes,
        data_start_bytes,
        last_used_byte_end,
        used_extents: coalesced,
    })
}
