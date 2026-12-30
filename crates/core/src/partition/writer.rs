//! 分割表寫入、回溯備份（Rollback Backup）、磁碟初始化（MBR/GPT）與 4K/1MiB 對齊建區。

use super::alignment::{ALIGN_1MIB_BYTES, ALIGN_4K_BYTES};
use super::{analyze_partition_table, PartitionInfo, PartitionStyle, PartitionTableInfo};
use crate::disk::BlockDevice;
use crate::error::CloneError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use xxhash_rust::xxh3::xxh3_64;

/// 標準 GPT 分割區項目數量與每筆大小（128 × 128 = 16 KiB）。
pub const GPT_NUM_ENTRIES: u32 = 128;
pub const GPT_ENTRY_SIZE: u32 = 128;
pub const GPT_ARRAY_BYTES: u64 = (GPT_NUM_ENTRIES as u64) * (GPT_ENTRY_SIZE as u64);

// 標準 GPT Partition Type GUID
pub const GUID_EFI_SYSTEM: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const GUID_MS_RESERVED: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
pub const GUID_BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
pub const GUID_WINRE: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
pub const GUID_LINUX_FS: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
pub const GUID_LINUX_SWAP: &str = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f";

static UUID_SEQ: AtomicU64 = AtomicU64::new(1);

/// 計算指定邏輯磁區大小下的 GPT 首尾可用 LBA 範圍。
pub fn gpt_layout_bounds(
    total_lbas: u64,
    sector_size: u64,
) -> Result<(u64, u64, u64, u64), CloneError> {
    let array_sectors = GPT_ARRAY_BYTES.div_ceil(sector_size.max(512));
    // 至少需容納 LBA0(PMBR) + LBA1(Primary) + array + 1 usable + array + Backup
    let min_lbas = 3 + array_sectors * 2;
    if total_lbas < min_lbas {
        return Err(CloneError::PartitionTableError(format!(
            "磁碟總磁區數（{}）不足以容納 GPT 結構（至少需 {} 磁區）。",
            total_lbas, min_lbas
        )));
    }
    let first_usable_lba = 2 + array_sectors;
    let backup_entries_lba = total_lbas - 1 - array_sectors;
    let last_usable_lba = backup_entries_lba - 1;
    Ok((
        array_sectors,
        first_usable_lba,
        last_usable_lba,
        backup_entries_lba,
    ))
}

/// 分割表前後關鍵磁區之回溯備份檔案格式（供 MBR ↔ GPT 轉換失敗時一鍵還原）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionBackup {
    pub version: u32,
    pub timestamp_unix: u64,
    pub disk_size_bytes: u64,
    pub logical_sector_size: u32,
    pub head_sectors_hex: String,
    pub tail_start_lba: u64,
    pub tail_sectors_hex: String,
    pub digest_xxh3: u64,
}

fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(LUT[(b >> 4) as usize] as char);
        s.push(LUT[(b & 0x0F) as usize] as char);
    }
    s
}

fn hex_decode(s: &str) -> Result<Vec<u8>, CloneError> {
    if !s.len().is_multiple_of(2) {
        return Err(CloneError::PartitionTableError(
            "備份檔十六進位資料長度異常。".to_string(),
        ));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.as_chunks::<2>().0 {
        let hi = val(pair[0]).ok_or_else(|| {
            CloneError::PartitionTableError("備份檔包含無效十六進位字元。".to_string())
        })?;
        let lo = val(pair[1]).ok_or_else(|| {
            CloneError::PartitionTableError("備份檔包含無效十六進位字元。".to_string())
        })?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn compute_backup_digest(head: &[u8], tail: &[u8], disk_size: u64, lss: u32, tail_lba: u64) -> u64 {
    let mut combined = Vec::with_capacity(head.len() + tail.len() + 20);
    combined.extend_from_slice(&disk_size.to_le_bytes());
    combined.extend_from_slice(&lss.to_le_bytes());
    combined.extend_from_slice(&tail_lba.to_le_bytes());
    combined.extend_from_slice(head);
    combined.extend_from_slice(tail);
    xxh3_64(&combined)
}

/// 擷取磁碟前端與尾端之分割表關鍵磁區（供回溯保護）。
pub fn capture_partition_backup(dev: &dyn BlockDevice) -> Result<PartitionBackup, CloneError> {
    let lss = dev.logical_sector_size().max(512) as u64;
    let disk_size = dev.size_bytes();
    let total_lbas = disk_size / lss;
    let (array_sectors, _, _, backup_entries_lba) = gpt_layout_bounds(total_lbas, lss)?;

    let head_sectors = 2 + array_sectors; // LBA0..=first_usable-1
    let tail_sectors = array_sectors + 1; // backup entries + backup header

    let mut head = vec![0u8; (head_sectors * lss) as usize];
    dev.read_at(0, &mut head)?;

    let mut tail = vec![0u8; (tail_sectors * lss) as usize];
    dev.read_at(backup_entries_lba * lss, &mut tail)?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let digest = compute_backup_digest(&head, &tail, disk_size, lss as u32, backup_entries_lba);

    Ok(PartitionBackup {
        version: 1,
        timestamp_unix: ts,
        disk_size_bytes: disk_size,
        logical_sector_size: lss as u32,
        head_sectors_hex: hex_encode(&head),
        tail_start_lba: backup_entries_lba,
        tail_sectors_hex: hex_encode(&tail),
        digest_xxh3: digest,
    })
}

/// 將回溯備份結構寫入 JSON 檔案。
pub fn save_partition_backup(backup: &PartitionBackup, path: &Path) -> Result<(), CloneError> {
    let json = serde_json::to_string_pretty(backup)
        .map_err(|e| CloneError::PartitionTableError(format!("序列化回溯備份失敗：{}", e)))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(path, json)
        .map_err(|e| CloneError::io(format!("寫入分割表回溯備份 {}", path.display()), e))
}

/// 由 JSON 回溯備份檔驗證雜湊並還原磁碟前後分割表關鍵磁區。
pub fn restore_partition_backup(
    dev: &dyn BlockDevice,
    path: &Path,
) -> Result<PartitionTableInfo, CloneError> {
    let content = fs::read_to_string(path)
        .map_err(|e| CloneError::io(format!("讀取分割表回溯備份 {}", path.display()), e))?;
    let backup: PartitionBackup = serde_json::from_str(&content)
        .map_err(|e| CloneError::PartitionTableError(format!("解析回溯備份檔失敗：{}", e)))?;

    if backup.disk_size_bytes != dev.size_bytes() {
        return Err(CloneError::SafetyBlocked(format!(
            "備份檔紀錄的磁碟容量（{} B）與目標磁碟（{} B）不符，已拒絕還原以防誤覆寫。",
            backup.disk_size_bytes,
            dev.size_bytes()
        )));
    }
    if backup.logical_sector_size != dev.logical_sector_size().max(512) {
        return Err(CloneError::SafetyBlocked(
            "備份檔紀錄的邏輯磁區大小與目標磁碟不符，已拒絕還原。".to_string(),
        ));
    }

    let head = hex_decode(&backup.head_sectors_hex)?;
    let tail = hex_decode(&backup.tail_sectors_hex)?;
    let expected = compute_backup_digest(
        &head,
        &tail,
        backup.disk_size_bytes,
        backup.logical_sector_size,
        backup.tail_start_lba,
    );
    if expected != backup.digest_xxh3 {
        return Err(CloneError::VerificationMismatch {
            expected: backup.digest_xxh3,
            actual: expected,
        });
    }

    let lss = backup.logical_sector_size as u64;
    dev.write_at(0, &head)?;
    dev.write_at(backup.tail_start_lba * lss, &tail)?;
    dev.flush()?;

    analyze_partition_table(dev)
}

/// 產生符合 RFC 4122 v4 位元標記的 16 位元組 UEFI mixed-endian GUID（零外部依賴）。
pub fn generate_uuid_v4_bytes(seed_salt: u64) -> [u8; 16] {
    let seq = UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let pid = std::process::id() as u64;

    let mut seed1 = [0u8; 24];
    seed1[0..8].copy_from_slice(&nanos.to_le_bytes());
    seed1[8..16].copy_from_slice(&seq.to_le_bytes());
    seed1[16..24].copy_from_slice(&(seed_salt ^ pid).to_le_bytes());

    let mut seed2 = seed1;
    seed2[0..8].copy_from_slice(&(nanos.rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15).to_le_bytes());

    let h1 = xxh3_64(&seed1);
    let h2 = xxh3_64(&seed2);
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&h1.to_le_bytes());
    b[8..16].copy_from_slice(&h2.to_le_bytes());
    // UEFI mixed-endian: data3 hi byte 在 offset 7；RFC 4122 variant 在 offset 8
    b[7] = (b[7] & 0x0F) | 0x40; // version 4
    b[8] = (b[8] & 0x3F) | 0x80; // variant 10xx
    b
}

/// 將標準 GUID 字串轉為 UEFI mixed-endian 16 位元組。
pub fn parse_guid_to_le_bytes(s: &str) -> Result<[u8; 16], CloneError> {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return Err(CloneError::InvalidParameter(format!(
            "無效的 GUID 格式：{}",
            s
        )));
    }
    let raw = hex_decode(&hex)?;
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    out[4..6].copy_from_slice(&[raw[5], raw[4]]);
    out[6..8].copy_from_slice(&[raw[7], raw[6]]);
    out[8..16].copy_from_slice(&raw[8..16]);
    Ok(out)
}

/// 單一 GPT 分割區寫入規格。
#[derive(Debug, Clone)]
pub struct GptEntrySpec {
    pub type_guid: String,
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
    pub name: String,
}

/// 建立標準 GPT Protective MBR (LBA 0, type 0xEE)。
pub fn build_protective_mbr(total_lbas: u64) -> [u8; 512] {
    let mut mbr = [0u8; 512];
    let slot = 446;
    mbr[slot] = 0x00; // non-bootable
    mbr[slot + 1] = 0x00;
    mbr[slot + 2] = 0x02;
    mbr[slot + 3] = 0x00;
    mbr[slot + 4] = 0xEE; // GPT Protective
    mbr[slot + 5] = 0xFF;
    mbr[slot + 6] = 0xFF;
    mbr[slot + 7] = 0xFF;
    mbr[slot + 8..slot + 12].copy_from_slice(&1u32.to_le_bytes());
    let span = total_lbas.saturating_sub(1).min(u32::MAX as u64) as u32;
    mbr[slot + 12..slot + 16].copy_from_slice(&span.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    mbr
}

/// 寫入完整的 Protective MBR + Primary GPT + Backup GPT 並重新驗證 CRC32。
pub fn write_gpt_table(
    dev: &dyn BlockDevice,
    disk_guid: [u8; 16],
    entries: &[GptEntrySpec],
) -> Result<PartitionTableInfo, CloneError> {
    let sector_size = dev.logical_sector_size().max(512) as u64;
    let total_lbas = dev.size_bytes() / sector_size;
    let (array_sectors, first_usable_lba, last_usable_lba, backup_entries_lba) =
        gpt_layout_bounds(total_lbas, sector_size)?;

    if entries.len() > GPT_NUM_ENTRIES as usize {
        return Err(CloneError::InvalidParameter(format!(
            "GPT 分割區數量（{}）超過標準上限 {}",
            entries.len(),
            GPT_NUM_ENTRIES
        )));
    }

    let mut array = vec![0u8; GPT_ARRAY_BYTES as usize];
    for (idx, e) in entries.iter().enumerate() {
        let base = idx * GPT_ENTRY_SIZE as usize;
        let t_guid = parse_guid_to_le_bytes(&e.type_guid)?;
        array[base..base + 16].copy_from_slice(&t_guid);
        array[base + 16..base + 32].copy_from_slice(&e.unique_guid);
        array[base + 32..base + 40].copy_from_slice(&e.first_lba.to_le_bytes());
        array[base + 40..base + 48].copy_from_slice(&e.last_lba.to_le_bytes());
        array[base + 48..base + 56].copy_from_slice(&e.attributes.to_le_bytes());
        // 名稱：最多 36 個 UTF-16LE code unit（嚴格遵守字元邊界，完整保留「鈊」U+920A）
        for (ci, cu) in e.name.encode_utf16().take(36).enumerate() {
            let p = base + 56 + ci * 2;
            array[p..p + 2].copy_from_slice(&cu.to_le_bytes());
        }
    }

    let array_crc = crc32fast::hash(&array);
    let make_header = |my_lba: u64, alt_lba: u64, entries_lba: u64| -> Vec<u8> {
        let mut h = vec![0u8; sector_size as usize];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // Rev 1.0
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&first_usable_lba.to_le_bytes());
        h[48..56].copy_from_slice(&last_usable_lba.to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&GPT_NUM_ENTRIES.to_le_bytes());
        h[84..88].copy_from_slice(&GPT_ENTRY_SIZE.to_le_bytes());
        h[88..92].copy_from_slice(&array_crc.to_le_bytes());
        let h_crc = crc32fast::hash(&h[..92]);
        h[16..20].copy_from_slice(&h_crc.to_le_bytes());
        h
    };

    let pmbr_512 = build_protective_mbr(total_lbas);
    let mut pmbr = vec![0u8; sector_size as usize];
    pmbr[..512].copy_from_slice(&pmbr_512);

    let backup_lba = total_lbas - 1;
    let primary_hdr = make_header(1, backup_lba, 2);
    let backup_hdr = make_header(backup_lba, 1, backup_entries_lba);

    // 寫入對齊磁區之分割區陣列（確保 512/4Kn 一致）
    let mut array_padded = vec![0u8; (array_sectors * sector_size) as usize];
    array_padded[..array.len()].copy_from_slice(&array);

    dev.write_at(0, &pmbr)?;
    dev.write_at(sector_size, &primary_hdr)?;
    dev.write_at(2 * sector_size, &array_padded)?;
    dev.write_at(backup_entries_lba * sector_size, &array_padded)?;
    dev.write_at(backup_lba * sector_size, &backup_hdr)?;
    dev.flush()?;

    analyze_partition_table(dev)
}

/// 初始化空白/未格式化磁碟為全新 MBR 或 GPT（會清除首尾舊殘留分割表簽章）。
pub fn initialize_disk(
    dev: &dyn BlockDevice,
    style: PartitionStyle,
) -> Result<PartitionTableInfo, CloneError> {
    if matches!(style, PartitionStyle::Uninitialized) {
        return Err(CloneError::InvalidParameter(
            "初始化目標格式必須為 MBR 或 GPT。".to_string(),
        ));
    }

    let sector_size = dev.logical_sector_size().max(512) as u64;
    let total_lbas = dev.size_bytes() / sector_size;
    let (array_sectors, _, _, backup_entries_lba) = gpt_layout_bounds(total_lbas, sector_size)?;

    // 清除首尾舊 GPT / MBR 殘留，防止雙重表頭幽靈衝突
    let head_clear = vec![0u8; ((2 + array_sectors) * sector_size) as usize];
    let tail_clear = vec![0u8; ((array_sectors + 1) * sector_size) as usize];
    dev.write_at(0, &head_clear)?;
    dev.write_at(backup_entries_lba * sector_size, &tail_clear)?;

    match style {
        PartitionStyle::Mbr => {
            let mut mbr = vec![0u8; sector_size as usize];
            let guid = generate_uuid_v4_bytes(0x4D42_5230);
            let mut sig = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
            if sig == 0 {
                sig = 0x5358_5043; // "SXPC"
            }
            mbr[440..444].copy_from_slice(&sig.to_le_bytes());
            mbr[510] = 0x55;
            mbr[511] = 0xAA;
            dev.write_at(0, &mbr)?;
            dev.flush()?;
            analyze_partition_table(dev)
        }
        PartitionStyle::Gpt => {
            let disk_guid = generate_uuid_v4_bytes(0x4750_5430);
            write_gpt_table(dev, disk_guid, &[])
        }
        PartitionStyle::Uninitialized => unreachable!(),
    }
}

/// 建立分割區時可選的類型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NewPartitionKind {
    NtfsOrExfat,
    Fat32,
    EfiSystem,
    WinRe,
    Linux,
}

impl NewPartitionKind {
    pub fn gpt_type_guid(&self) -> &'static str {
        match self {
            Self::NtfsOrExfat | Self::Fat32 => GUID_BASIC_DATA,
            Self::EfiSystem => GUID_EFI_SYSTEM,
            Self::WinRe => GUID_WINRE,
            Self::Linux => GUID_LINUX_FS,
        }
    }

    pub fn mbr_type_byte(&self) -> u8 {
        match self {
            Self::NtfsOrExfat => 0x07,
            Self::Fat32 => 0x0C,
            Self::EfiSystem => 0xEF,
            Self::WinRe => 0x27,
            Self::Linux => 0x83,
        }
    }
}

/// 新增 4K/1MiB 對齊分割區規格。
#[derive(Debug, Clone)]
pub struct NewPartitionSpec {
    pub kind: NewPartitionKind,
    pub label: String,
    pub start_bytes: Option<u64>,
    pub size_bytes: Option<u64>,
    pub bootable: bool,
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

/// 在既有 MBR 或 GPT 磁碟上建立強制 1 MiB / 4K 對齊的新分割區。
pub fn create_aligned_partition(
    dev: &dyn BlockDevice,
    spec: &NewPartitionSpec,
) -> Result<PartitionInfo, CloneError> {
    let table = analyze_partition_table(dev)?;
    if matches!(table.style, PartitionStyle::Uninitialized) {
        return Err(CloneError::PartitionTableError(
            "磁碟尚未初始化，請先執行 MBR 或 GPT 初始化。".to_string(),
        ));
    }

    let sector_size = dev.logical_sector_size().max(512) as u64;
    let total_lbas = dev.size_bytes() / sector_size;
    let (_, first_usable_lba, last_usable_lba, _) = gpt_layout_bounds(total_lbas, sector_size)?;
    let usable_start_bytes = first_usable_lba * sector_size;
    let usable_end_bytes = (last_usable_lba + 1) * sector_size;

    // 選出目標未配置空間
    let target_region = if let Some(req_start) = spec.start_bytes {
        table
            .unallocated_regions
            .iter()
            .find(|r| req_start >= r.start_bytes && req_start < r.start_bytes + r.size_bytes)
            .cloned()
            .ok_or_else(|| {
                CloneError::InvalidParameter("指定的起始位置不在未配置空間內。".to_string())
            })?
    } else {
        table
            .unallocated_regions
            .iter()
            .max_by_key(|r| r.size_bytes)
            .cloned()
            .ok_or_else(|| {
                CloneError::InvalidParameter(
                    "磁碟上沒有足夠的未配置空間可建立新分割區。".to_string(),
                )
            })?
    };

    let region_start = spec
        .start_bytes
        .unwrap_or(target_region.start_bytes)
        .max(usable_start_bytes);
    let region_end = (target_region.start_bytes + target_region.size_bytes).min(usable_end_bytes);

    // 強制對齊 1 MiB 邊界（若空間極小則退回 4K 對齊）
    let mut start_b = align_up(region_start, ALIGN_1MIB_BYTES);
    if start_b >= region_end {
        start_b = align_up(region_start, ALIGN_4K_BYTES);
    }
    let avail = region_end.saturating_sub(start_b);
    let raw_size = spec.size_bytes.unwrap_or(avail).min(avail);
    let size_b = align_down(raw_size, sector_size.max(ALIGN_4K_BYTES));

    if size_b < ALIGN_1MIB_BYTES {
        return Err(CloneError::InvalidParameter(
            "可用空間小於 1 MiB，無法建立 4K 對齊分割區。".to_string(),
        ));
    }

    let first_lba = start_b / sector_size;
    let sector_count = size_b / sector_size;
    let last_lba = first_lba + sector_count - 1;

    match table.style {
        PartitionStyle::Mbr => {
            if first_lba > u32::MAX as u64 || sector_count > u32::MAX as u64 {
                return Err(CloneError::SafetyBlocked(
                    "MBR 分割表無法定址超過 2 TiB 的範圍，請改用 GPT。".to_string(),
                ));
            }
            let mut mbr = vec![0u8; sector_size as usize];
            dev.read_at(0, &mut mbr)?;
            let mut empty_slot = None;
            for i in 0..4 {
                if mbr[446 + i * 16 + 4] == 0 {
                    empty_slot = Some(i);
                    break;
                }
            }
            let slot = empty_slot.ok_or_else(|| {
                CloneError::SafetyBlocked(
                    "MBR 最多僅支援 4 個主分割區槽位，目前皆已使用。".to_string(),
                )
            })?;

            let off = 446 + slot * 16;
            mbr[off] = if spec.bootable { 0x80 } else { 0x00 };
            mbr[off + 1] = 0xFE;
            mbr[off + 2] = 0xFF;
            mbr[off + 3] = 0xFF;
            mbr[off + 4] = spec.kind.mbr_type_byte();
            mbr[off + 5] = 0xFE;
            mbr[off + 6] = 0xFF;
            mbr[off + 7] = 0xFF;
            mbr[off + 8..off + 12].copy_from_slice(&(first_lba as u32).to_le_bytes());
            mbr[off + 12..off + 16].copy_from_slice(&(sector_count as u32).to_le_bytes());
            mbr[510] = 0x55;
            mbr[511] = 0xAA;

            dev.write_at(0, &mbr)?;
            dev.flush()?;
        }
        PartitionStyle::Gpt => {
            let disk_guid = parse_guid_to_le_bytes(&table.disk_signature_or_guid)
                .unwrap_or_else(|_| generate_uuid_v4_bytes(0x4750_5431));
            // 讀取既有 GPT 分割區陣列完整保留其 unique_guid / attributes / 名稱
            let mut entries = read_existing_gpt_entry_specs(dev, sector_size)?;
            entries.push(GptEntrySpec {
                type_guid: spec.kind.gpt_type_guid().to_string(),
                unique_guid: generate_uuid_v4_bytes(first_lba),
                first_lba,
                last_lba,
                attributes: 0,
                name: spec.label.clone(),
            });
            write_gpt_table(dev, disk_guid, &entries)?;
        }
        PartitionStyle::Uninitialized => unreachable!(),
    }

    let updated = analyze_partition_table(dev)?;
    updated
        .partitions
        .into_iter()
        .find(|p| p.start_lba == first_lba)
        .ok_or_else(|| {
            CloneError::PartitionTableError("寫入新分割區後重新驗證找不到項目。".to_string())
        })
}

pub(crate) fn read_existing_gpt_entry_specs(
    dev: &dyn BlockDevice,
    sector_size: u64,
) -> Result<Vec<GptEntrySpec>, CloneError> {
    let mut hdr = vec![0u8; sector_size as usize];
    dev.read_at(sector_size, &mut hdr)?;
    if hdr.len() < 92 || &hdr[..8] != b"EFI PART" {
        return Err(CloneError::PartitionTableError(
            "讀取既有主 GPT 表頭失敗。".to_string(),
        ));
    }
    let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let num_entries = u32::from_le_bytes(hdr[80..84].try_into().unwrap());
    let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap());
    let raw_len = (num_entries as u64) * (entry_size as u64);
    let aligned_len = raw_len.div_ceil(sector_size) * sector_size;
    let mut raw = vec![0u8; aligned_len as usize];
    dev.read_at(entries_lba * sector_size, &mut raw)?;

    let mut out = Vec::new();
    for i in 0..num_entries as usize {
        let off = i * entry_size as usize;
        let e = &raw[off..off + entry_size as usize];
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let mut unique = [0u8; 16];
        unique.copy_from_slice(&e[16..32]);
        let mut name_u16 = [0u16; 36];
        for (idx, chunk) in e[56..128].as_chunks::<2>().0.iter().enumerate() {
            name_u16[idx] = u16::from_le_bytes(*chunk);
        }
        out.push(GptEntrySpec {
            type_guid: super::gpt::format_guid_le(&e[..16]),
            unique_guid: unique,
            first_lba: u64::from_le_bytes(e[32..40].try_into().unwrap()),
            last_lba: u64::from_le_bytes(e[40..48].try_into().unwrap()),
            attributes: u64::from_le_bytes(e[48..56].try_into().unwrap()),
            name: crate::text_zhtw::from_utf16_trimmed(&name_u16),
        });
    }
    Ok(out)
}
