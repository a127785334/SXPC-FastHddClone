//! NTFS 唯讀空間配置圖 (`$Bitmap`) 解析器與 Boot Sector 邊界更新工具。
//!
//! 工程安全原則：本模組**不修改** NTFS `$MFT` / `$LogFile` / `$Bitmap` 內部結構，
//! 僅唯讀解析 `$Bitmap`（同時支援 Resident 與 Non-Resident Data Runs）以跳過空白區塊
//! 與偵測尾端資料位置；實際擴容/縮容 `$Bitmap` 仍交由 Windows 原生 `FSCTL_EXTEND_VOLUME` / `ntfs.sys` 處理。

use crate::disk::BlockDevice;
use crate::error::CloneError;
use serde::{Deserialize, Serialize};

/// 相對於分割區起點之有效資料區間（位元組）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub offset: u64,
    pub len: u64,
}

/// 預設 I/O 合併空白間隙門檻（256 KiB：小於此空白直接連續讀取以減少尋道與 IOPS）。
pub const DEFAULT_COALESCE_GAP_BYTES: u64 = 256 * 1024;

/// NTFS 分割區已使用空間與 `$Bitmap` 分析結果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NtfsUsageInfo {
    pub bytes_per_sector: u32,
    pub sectors_per_cluster: u32,
    pub cluster_size: u64,
    pub total_sectors: u64,
    pub total_clusters: u64,
    pub used_clusters: u64,
    pub free_clusters: u64,
    pub total_bytes: u64,
    pub used_bytes: u64,
    /// 最後一個已配置叢集索引
    pub last_used_cluster: u64,
    /// 最後一個已配置叢集尾端相對分割區起點之位元組偏移（大烤小安全邊界！）
    pub last_used_byte_end: u64,
    /// 合併後的連續有效資料區間（含 Boot Sector）
    pub used_extents: Vec<ByteRange>,
}

/// 將相鄰或間隔小於 `gap_bytes` 的區間合併，提升循序讀取吞吐量。
pub fn coalesce_byte_ranges(mut ranges: Vec<ByteRange>, gap_bytes: u64) -> Vec<ByteRange> {
    ranges.retain(|r| r.len > 0);
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by_key(|r| r.offset);
    let mut out: Vec<ByteRange> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = out.last_mut() {
            let last_end = last.offset.saturating_add(last.len);
            if r.offset <= last_end.saturating_add(gap_bytes) {
                let new_end = last_end.max(r.offset.saturating_add(r.len));
                last.len = new_end - last.offset;
                continue;
            }
        }
        out.push(r);
    }
    out
}

fn decode_sectors_per_cluster(raw: u8) -> Result<u32, CloneError> {
    if raw == 0 {
        return Err(CloneError::PartitionTableError(
            "NTFS BPB sectors_per_cluster 為 0。".to_string(),
        ));
    }
    if raw <= 128 {
        Ok(raw as u32)
    } else {
        let shift = 256u32 - raw as u32;
        if shift > 24 {
            return Err(CloneError::PartitionTableError(
                "NTFS BPB sectors_per_cluster 數值異常。".to_string(),
            ));
        }
        Ok(1u32 << shift)
    }
}

fn decode_mft_record_size(raw: i8, cluster_size: u64) -> Result<usize, CloneError> {
    if raw > 0 {
        Ok((raw as u64).saturating_mul(cluster_size) as usize)
    } else {
        let shift = (-raw) as u32;
        if !(9..=20).contains(&shift) {
            return Err(CloneError::PartitionTableError(format!(
                "NTFS MFT 紀錄大小異常：{}",
                raw
            )));
        }
        Ok(1usize << shift)
    }
}

/// 套用 NTFS Update Sequence Array (USA) fixup 還原每個 512B 磁區末尾 2 位元組。
fn apply_usa_fixup(record: &mut [u8]) -> Result<(), CloneError> {
    if record.len() < 512 || &record[0..4] != b"FILE" {
        return Err(CloneError::PartitionTableError(
            "NTFS $Bitmap MFT 紀錄簽章並非 FILE。".to_string(),
        ));
    }
    let usa_off = u16::from_le_bytes([record[4], record[5]]) as usize;
    let usa_cnt = u16::from_le_bytes([record[6], record[7]]) as usize;
    if usa_cnt < 2 || usa_off + usa_cnt * 2 > record.len() {
        return Err(CloneError::PartitionTableError(
            "NTFS MFT USA fixup 陣列範圍異常。".to_string(),
        ));
    }
    let usn = [record[usa_off], record[usa_off + 1]];
    let num_sectors = usa_cnt - 1;
    for i in 0..num_sectors {
        let end_off = (i + 1) * 512 - 2;
        if end_off + 2 > record.len() {
            break;
        }
        // 驗證磁區尾端標記是否與 USN 一致；若損毀則報錯保護資料
        if record[end_off] != usn[0] || record[end_off + 1] != usn[1] {
            return Err(CloneError::PartitionTableError(format!(
                "NTFS $Bitmap MFT 紀錄第 {} 磁區 fixup USN 驗證失敗。",
                i
            )));
        }
        let fix = usa_off + 2 + i * 2;
        record[end_off] = record[fix];
        record[end_off + 1] = record[fix + 1];
    }
    Ok(())
}

fn read_unsigned_le(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for (i, &b) in bytes.iter().enumerate() {
        val |= (b as u64) << (i * 8);
    }
    val
}

fn read_signed_le(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let mut val = read_unsigned_le(bytes);
    let sign_bit = 1u64 << (bytes.len() * 8 - 1);
    if val & sign_bit != 0 && bytes.len() < 8 {
        val |= !((1u64 << (bytes.len() * 8)) - 1);
    }
    val as i64
}

/// 解碼 NTFS Non-Resident `$DATA` attribute 的 data runs 並讀取 `$Bitmap` 內容。
fn read_nonresident_bitmap(
    dev: &dyn BlockDevice,
    part_start_bytes: u64,
    part_size_bytes: u64,
    cluster_size: u64,
    runs: &[u8],
    data_size: usize,
) -> Result<Vec<u8>, CloneError> {
    let mut bitmap = Vec::with_capacity(data_size);
    let mut pos = 0usize;
    let mut cur_lcn = 0i64;

    while pos < runs.len() && bitmap.len() < data_size {
        let hdr = runs[pos];
        pos += 1;
        if hdr == 0 {
            break;
        }
        let len_sz = (hdr & 0x0F) as usize;
        let off_sz = ((hdr >> 4) & 0x0F) as usize;
        if len_sz == 0 || len_sz > 8 || off_sz > 8 || pos + len_sz + off_sz > runs.len() {
            return Err(CloneError::PartitionTableError(
                "NTFS $Bitmap Data Run 格式異常。".to_string(),
            ));
        }

        let run_clusters = read_unsigned_le(&runs[pos..pos + len_sz]);
        pos += len_sz;
        let run_bytes = run_clusters.saturating_mul(cluster_size);
        let remaining = data_size - bitmap.len();
        let to_take = (run_bytes.min(remaining as u64)) as usize;

        if off_sz == 0 {
            // Sparse run（全零）
            bitmap.resize(bitmap.len() + to_take, 0);
            continue;
        }

        let lcn_delta = read_signed_le(&runs[pos..pos + off_sz]);
        pos += off_sz;
        cur_lcn = cur_lcn.saturating_add(lcn_delta);
        if cur_lcn < 0 {
            return Err(CloneError::PartitionTableError(
                "NTFS $Bitmap Data Run 產生負數 LCN。".to_string(),
            ));
        }
        let rel_off = (cur_lcn as u64).saturating_mul(cluster_size);
        if rel_off.saturating_add(to_take as u64) > part_size_bytes {
            return Err(CloneError::PartitionTableError(
                "NTFS $Bitmap Data Run 超出分割區範圍。".to_string(),
            ));
        }
        let mut chunk = vec![0u8; to_take];
        dev.read_at(part_start_bytes + rel_off, &mut chunk)?;
        bitmap.extend_from_slice(&chunk);
    }

    Ok(bitmap)
}

/// 唯讀解析 NTFS 分割區 `$Bitmap`，取得實際已用容量、尾端有效資料偏移與合併區間。
pub fn analyze_ntfs_partition(
    dev: &dyn BlockDevice,
    part_start_bytes: u64,
    part_size_bytes: u64,
) -> Result<NtfsUsageInfo, CloneError> {
    let lss = dev.logical_sector_size().max(512) as usize;
    let mut boot = vec![0u8; lss.max(512)];
    dev.read_at(part_start_bytes, &mut boot)?;
    if &boot[3..11] != b"NTFS    " {
        return Err(CloneError::PartitionTableError(
            "分割區並非有效 NTFS 檔案系統。".to_string(),
        ));
    }

    let bps = u16::from_le_bytes([boot[11], boot[12]]) as u32;
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return Err(CloneError::PartitionTableError(format!(
            "不支援的 NTFS bytes_per_sector：{}",
            bps
        )));
    }
    let spc = decode_sectors_per_cluster(boot[13])?;
    let cluster_size = (bps as u64) * (spc as u64);
    let total_sectors = u64::from_le_bytes(boot[40..48].try_into().unwrap());
    let total_bytes = total_sectors
        .saturating_mul(bps as u64)
        .min(part_size_bytes);
    let total_clusters = total_bytes / cluster_size;
    if total_clusters == 0 {
        return Err(CloneError::PartitionTableError(
            "NTFS 總叢集數為 0。".to_string(),
        ));
    }

    let mft_lcn = u64::from_le_bytes(boot[48..56].try_into().unwrap());
    let mft_rec_size = decode_mft_record_size(boot[64] as i8, cluster_size)?;
    let bitmap_rec_rel = mft_lcn
        .saturating_mul(cluster_size)
        .saturating_add(6u64.saturating_mul(mft_rec_size as u64));
    if bitmap_rec_rel.saturating_add(mft_rec_size as u64) > part_size_bytes {
        return Err(CloneError::PartitionTableError(
            "NTFS $Bitmap (MFT #6) 超出分割區範圍。".to_string(),
        ));
    }

    let mut rec = vec![0u8; mft_rec_size];
    dev.read_at(part_start_bytes + bitmap_rec_rel, &mut rec)?;
    apply_usa_fixup(&mut rec)?;

    // 走訪 MFT 屬性尋找未具名之 $DATA (type 0x80)
    let mut off = u16::from_le_bytes([rec[20], rec[21]]) as usize;
    let mut bitmap_bytes: Option<Vec<u8>> = None;

    while off + 16 <= rec.len() {
        let attr_type = u32::from_le_bytes([rec[off], rec[off + 1], rec[off + 2], rec[off + 3]]);
        if attr_type == 0xFFFF_FFFF || attr_type == 0 {
            break;
        }
        let attr_len =
            u32::from_le_bytes([rec[off + 4], rec[off + 5], rec[off + 6], rec[off + 7]]) as usize;
        if attr_len < 16 || off + attr_len > rec.len() {
            break;
        }
        let non_resident = rec[off + 8];
        let name_len = rec[off + 9];

        if attr_type == 0x80 && name_len == 0 {
            if non_resident == 0 {
                let c_len = u32::from_le_bytes([
                    rec[off + 16],
                    rec[off + 17],
                    rec[off + 18],
                    rec[off + 19],
                ]) as usize;
                let c_off = u16::from_le_bytes([rec[off + 20], rec[off + 21]]) as usize;
                if c_off + c_len <= attr_len {
                    bitmap_bytes = Some(rec[off + c_off..off + c_off + c_len].to_vec());
                }
            } else if attr_len >= 56 {
                let run_off = u16::from_le_bytes([rec[off + 32], rec[off + 33]]) as usize;
                let data_size = u64::from_le_bytes(rec[off + 48..off + 56].try_into().unwrap());
                // 防護異常超大值（1 GiB bitmap 已可表示 32 TiB 4K 叢集）
                let needed_bytes = total_clusters.div_ceil(8);
                let safe_size = data_size.min(needed_bytes).min(64 * 1024 * 1024) as usize;
                if run_off < attr_len {
                    let bm = read_nonresident_bitmap(
                        dev,
                        part_start_bytes,
                        part_size_bytes,
                        cluster_size,
                        &rec[off + run_off..off + attr_len],
                        safe_size,
                    )?;
                    bitmap_bytes = Some(bm);
                }
            }
            break;
        }
        off += attr_len;
    }

    let bitmap = bitmap_bytes.ok_or_else(|| {
        CloneError::PartitionTableError(
            "在 NTFS MFT #6 ($Bitmap) 中找不到 $DATA 屬性。".to_string(),
        )
    })?;

    // 掃描所有叢集使用位元，建立連續區間
    let mut used_clusters = 0u64;
    let mut last_used_cluster = 0u64;
    let mut raw_ranges = Vec::new();
    let mut run_start: Option<u64> = None;

    for cluster in 0..total_clusters {
        let byte_idx = (cluster / 8) as usize;
        let bit_idx = (cluster % 8) as u8;
        let allocated = byte_idx < bitmap.len() && (bitmap[byte_idx] & (1 << bit_idx)) != 0;

        if allocated {
            used_clusters += 1;
            last_used_cluster = cluster;
            if run_start.is_none() {
                run_start = Some(cluster);
            }
        } else if let Some(s) = run_start.take() {
            raw_ranges.push(ByteRange {
                offset: s * cluster_size,
                len: (cluster - s) * cluster_size,
            });
        }
    }
    if let Some(s) = run_start.take() {
        raw_ranges.push(ByteRange {
            offset: s * cluster_size,
            len: (total_clusters - s) * cluster_size,
        });
    }

    // 永遠保留最前端 Boot Sector 與尾端備份 Boot Sector
    raw_ranges.push(ByteRange {
        offset: 0,
        len: cluster_size.min(part_size_bytes),
    });
    let coalesced = coalesce_byte_ranges(raw_ranges, DEFAULT_COALESCE_GAP_BYTES);
    let last_used_byte_end = last_used_cluster
        .saturating_add(1)
        .saturating_mul(cluster_size)
        .min(part_size_bytes);
    let free_clusters = total_clusters.saturating_sub(used_clusters);
    let used_bytes = used_clusters.saturating_mul(cluster_size);

    Ok(NtfsUsageInfo {
        bytes_per_sector: bps,
        sectors_per_cluster: spc,
        cluster_size,
        total_sectors,
        total_clusters,
        used_clusters,
        free_clusters,
        total_bytes,
        used_bytes,
        last_used_cluster,
        last_used_byte_end,
        used_extents: coalesced,
    })
}

/// 更新 NTFS 主 Boot Sector 與尾端備份 Boot Sector 之 `TotalSectors`（供小烤大 / 大烤小邊界同步）。
pub fn update_ntfs_boot_total_sectors(
    dev: &dyn BlockDevice,
    part_start_bytes: u64,
    new_part_size_bytes: u64,
) -> Result<(), CloneError> {
    let lss = dev.logical_sector_size().max(512) as usize;
    let mut boot = vec![0u8; lss.max(512)];
    dev.read_at(part_start_bytes, &mut boot)?;
    if &boot[3..11] != b"NTFS    " {
        return Err(CloneError::PartitionTableError(
            "目標分割區並非 NTFS，無法更新 BPB TotalSectors。".to_string(),
        ));
    }
    let bps = u16::from_le_bytes([boot[11], boot[12]]) as u64;
    if bps == 0 || new_part_size_bytes < bps * 2 {
        return Err(CloneError::InvalidParameter(
            "新 NTFS 分割區容量過小。".to_string(),
        ));
    }
    // Microsoft NTFS 規範：BPB TotalSectors 不含最後一個 Backup Boot Sector
    let new_total_sectors = (new_part_size_bytes / bps) - 1;
    boot[40..48].copy_from_slice(&new_total_sectors.to_le_bytes());

    dev.write_at(part_start_bytes, &boot)?;
    let backup_off = part_start_bytes + new_part_size_bytes - bps;
    dev.write_at(backup_off, &boot[..bps as usize])?;
    dev.flush()?;
    Ok(())
}
