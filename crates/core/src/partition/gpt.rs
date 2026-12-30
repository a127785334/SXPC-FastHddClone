//! GPT (GUID Partition Table) 唯讀解析器，支援 CRC32 驗證與備份表頭自動回退。

use super::alignment::AlignmentStatus;
use super::{
    compute_unallocated_regions, PartitionCategory, PartitionInfo, PartitionStyle,
    PartitionTableInfo,
};
use crate::disk::BlockDevice;
use crate::error::CloneError;
use crate::text_zhtw::from_utf16_trimmed;

/// GPT Header 固定簽章 `"EFI PART"`。
pub const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

// 常見 GPT Partition Type GUID（標準小寫字串格式）
const GUID_EFI_SYSTEM: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GUID_MS_RESERVED: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const GUID_BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
const GUID_WINRE: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
const GUID_LDM_META: &str = "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3";
const GUID_LDM_DATA: &str = "af9b60a0-1431-4f62-bc68-3311714a69ad";
const GUID_LINUX_FS: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
const GUID_LINUX_SWAP: &str = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f";

/// 檢查磁區開頭是否具 `"EFI PART"` 簽章。
pub fn has_gpt_signature(sector: &[u8]) -> bool {
    sector.len() >= 8 && &sector[..8] == GPT_SIGNATURE
}

/// 將 UEFI mixed-endian 16-byte GUID 格式化為標準 `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`。
pub fn format_guid_le(b: &[u8]) -> String {
    debug_assert!(b.len() >= 16);
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        d1, d2, d3, b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 判斷 GUID 是否全為零（代表空分割區欄位）。
fn is_zero_guid(b: &[u8]) -> bool {
    b.iter().all(|&x| x == 0)
}

/// 將常見 GPT Type GUID 轉為繁體中文類型說明與視覺分類。
pub fn gpt_type_info(guid: &str) -> (&'static str, PartitionCategory) {
    match guid {
        GUID_EFI_SYSTEM => ("EFI 系統分割區 (ESP)", PartitionCategory::Efi),
        GUID_MS_RESERVED => ("Microsoft 保留區 (MSR)", PartitionCategory::Msr),
        GUID_BASIC_DATA => (
            "基本資料分割區 (NTFS/FAT/exFAT)",
            PartitionCategory::WindowsData,
        ),
        GUID_WINRE => ("Windows 復原環境 (WinRE)", PartitionCategory::WinRe),
        GUID_LDM_META => ("LDM 中繼資料 (動態磁碟)", PartitionCategory::WindowsData),
        GUID_LDM_DATA => ("LDM 資料區 (動態磁碟)", PartitionCategory::WindowsData),
        GUID_LINUX_FS => ("Linux 檔案系統 (ext4/btrfs)", PartitionCategory::Linux),
        GUID_LINUX_SWAP => ("Linux Swap 交換區", PartitionCategory::Swap),
        _ => ("其他 GPT 分割區", PartitionCategory::Other),
    }
}

struct GptHeader {
    header_size: u32,
    first_usable_lba: u64,
    last_usable_lba: u64,
    disk_guid: String,
    partition_entry_lba: u64,
    num_partition_entries: u32,
    size_of_partition_entry: u32,
    partition_entry_array_crc32: u32,
}

fn decode_and_verify_header(sector: &[u8]) -> Result<GptHeader, String> {
    if sector.len() < 92 {
        return Err("GPT 表頭緩衝區小於 92 位元組".to_string());
    }
    if &sector[..8] != GPT_SIGNATURE {
        return Err("缺少 EFI PART 簽章".to_string());
    }
    let header_size = u32::from_le_bytes([sector[12], sector[13], sector[14], sector[15]]);
    if !(92..=sector.len() as u32).contains(&header_size) {
        return Err(format!("GPT header_size 異常：{}", header_size));
    }
    let stored_crc = u32::from_le_bytes([sector[16], sector[17], sector[18], sector[19]]);
    let mut header_copy = sector[..header_size as usize].to_vec();
    header_copy[16..20].fill(0);
    let calc_crc = crc32fast::hash(&header_copy);
    if calc_crc != stored_crc {
        return Err(format!(
            "GPT 表頭 CRC32 不符（儲存 0x{:08X} != 計算 0x{:08X}）",
            stored_crc, calc_crc
        ));
    }

    let first_usable_lba = u64::from_le_bytes(sector[40..48].try_into().unwrap());
    let last_usable_lba = u64::from_le_bytes(sector[48..56].try_into().unwrap());
    let disk_guid = format_guid_le(&sector[56..72]);
    let partition_entry_lba = u64::from_le_bytes(sector[72..80].try_into().unwrap());
    let num_partition_entries = u32::from_le_bytes(sector[80..84].try_into().unwrap());
    let size_of_partition_entry = u32::from_le_bytes(sector[84..88].try_into().unwrap());
    let partition_entry_array_crc32 = u32::from_le_bytes(sector[88..92].try_into().unwrap());

    if size_of_partition_entry < 128 || num_partition_entries == 0 || num_partition_entries > 4096 {
        return Err(format!(
            "GPT 分割區項目配置異常（count={}, size={}）",
            num_partition_entries, size_of_partition_entry
        ));
    }

    Ok(GptHeader {
        header_size,
        first_usable_lba,
        last_usable_lba,
        disk_guid,
        partition_entry_lba,
        num_partition_entries,
        size_of_partition_entry,
        partition_entry_array_crc32,
    })
}

fn read_entries_with_header(
    dev: &dyn BlockDevice,
    hdr: &GptHeader,
    sector_size: u64,
    disk_size: u64,
) -> Result<Vec<PartitionInfo>, String> {
    let array_len = (hdr.num_partition_entries as u64)
        .checked_mul(hdr.size_of_partition_entry as u64)
        .ok_or_else(|| "GPT 分割區陣列長度溢位".to_string())?;
    let array_offset = hdr
        .partition_entry_lba
        .checked_mul(sector_size)
        .ok_or_else(|| "GPT 分割區陣列偏移溢位".to_string())?;
    if array_offset.saturating_add(array_len) > disk_size {
        return Err("GPT 分割區陣列超出磁碟容量".to_string());
    }

    // 讀取時對齊磁區邊界以相容 Windows FILE_FLAG_NO_BUFFERING
    let aligned_len = array_len.div_ceil(sector_size) * sector_size;
    let mut raw = vec![0u8; aligned_len as usize];
    dev.read_at(array_offset, &mut raw)
        .map_err(|e| format!("讀取 GPT 分割區陣列失敗：{}", e))?;
    raw.truncate(array_len as usize);

    let calc_array_crc = crc32fast::hash(&raw);
    if calc_array_crc != hdr.partition_entry_array_crc32 {
        return Err(format!(
            "GPT 分割區陣列 CRC32 不符（儲存 0x{:08X} != 計算 0x{:08X}）",
            hdr.partition_entry_array_crc32, calc_array_crc
        ));
    }

    let mut partitions = Vec::new();
    let mut index = 1u32;
    let entry_size = hdr.size_of_partition_entry as usize;

    for i in 0..hdr.num_partition_entries as usize {
        let base = i * entry_size;
        let entry = &raw[base..base + entry_size];
        if is_zero_guid(&entry[..16]) {
            continue;
        }
        let type_guid = format_guid_le(&entry[..16]);
        let first_lba = u64::from_le_bytes(entry[32..40].try_into().unwrap());
        let last_lba = u64::from_le_bytes(entry[40..48].try_into().unwrap());
        let sector_count = if last_lba >= first_lba {
            last_lba - first_lba + 1
        } else {
            0
        };
        let start_bytes = first_lba.saturating_mul(sector_size);
        let size_bytes = sector_count.saturating_mul(sector_size);

        // 名稱位於 offset 56..128（UTF-16LE，最多 36 個 code unit）
        let mut name_u16 = [0u16; 36];
        for (idx, chunk) in entry[56..128].as_chunks::<2>().0.iter().enumerate() {
            name_u16[idx] = u16::from_le_bytes(*chunk);
        }
        let decoded_name = from_utf16_trimmed(&name_u16);
        let (type_label, category) = gpt_type_info(&type_guid);
        let name = if decoded_name.is_empty() {
            format!("{} #{}", type_label, index)
        } else {
            decoded_name
        };

        partitions.push(PartitionInfo {
            index,
            name,
            type_label: type_label.to_string(),
            start_lba: first_lba,
            sector_count,
            start_bytes,
            size_bytes,
            bootable: matches!(category, PartitionCategory::Efi),
            alignment: AlignmentStatus::evaluate(start_bytes),
            category,
            is_logical: false,
            type_id: type_guid,
        });
        index += 1;
    }

    Ok(partitions)
}

/// 解析 GPT（優先主表頭 LBA 1，失敗則自動回退至磁碟尾端備份表頭）。
pub fn parse_gpt(
    dev: &dyn BlockDevice,
    has_protective_mbr: bool,
) -> Result<PartitionTableInfo, CloneError> {
    let sector_size = dev.logical_sector_size().max(512) as u64;
    let disk_size = dev.size_bytes();
    let total_lbas = disk_size / sector_size;
    if total_lbas < 3 {
        return Err(CloneError::PartitionTableError(
            "磁碟磁區數過少，無法容納 GPT".to_string(),
        ));
    }

    let mut warnings = Vec::new();
    if !has_protective_mbr {
        warnings.push("缺少標準保護性 MBR (0xEE)，但仍偵測到 GPT 表頭。".to_string());
    }

    let mut sector_buf = vec![0u8; sector_size as usize];

    // 嘗試主 GPT (LBA 1)
    let primary_err = match dev.read_at(sector_size, &mut sector_buf) {
        Ok(_) => match decode_and_verify_header(&sector_buf) {
            Ok(hdr) => match read_entries_with_header(dev, &hdr, sector_size, disk_size) {
                Ok(partitions) => {
                    return Ok(build_gpt_info(
                        hdr,
                        partitions,
                        warnings,
                        sector_size,
                        disk_size,
                    ));
                }
                Err(e) => e,
            },
            Err(e) => e,
        },
        Err(e) => e.to_string(),
    };

    // 自動回退至備份 GPT (last_lba)
    let backup_offset = (total_lbas - 1) * sector_size;
    dev.read_at(backup_offset, &mut sector_buf)?;
    let backup_hdr = decode_and_verify_header(&sector_buf).map_err(|e| {
        CloneError::PartitionTableError(format!(
            "主 GPT 失敗（{}），備份 GPT 亦無效（{}）",
            primary_err, e
        ))
    })?;
    let _ = backup_hdr.header_size;
    let partitions =
        read_entries_with_header(dev, &backup_hdr, sector_size, disk_size).map_err(|e| {
            CloneError::PartitionTableError(format!(
                "主 GPT 失敗（{}），備份 GPT 陣列無效（{}）",
                primary_err, e
            ))
        })?;

    warnings.push(format!(
        "警告：主 GPT 表頭或陣列已損壞（{}），已自動改用磁碟尾端備份 GPT 讀取成功。",
        primary_err
    ));

    Ok(build_gpt_info(
        backup_hdr,
        partitions,
        warnings,
        sector_size,
        disk_size,
    ))
}

fn build_gpt_info(
    hdr: GptHeader,
    partitions: Vec<PartitionInfo>,
    mut warnings: Vec<String>,
    sector_size: u64,
    disk_size: u64,
) -> PartitionTableInfo {
    let first_usable_bytes = hdr.first_usable_lba.saturating_mul(sector_size);
    let last_usable_excl = hdr
        .last_usable_lba
        .saturating_add(1)
        .saturating_mul(sector_size);
    let unallocated_regions =
        compute_unallocated_regions(disk_size, first_usable_bytes, last_usable_excl, &partitions);

    if partitions
        .iter()
        .any(|p| !matches!(p.category, PartitionCategory::Msr) && !p.alignment.is_aligned())
    {
        warnings.push("偵測到未 4K 對齊之 GPT 分割區，建議評估修正以發揮 SSD 效能。".to_string());
    }

    PartitionTableInfo {
        style: PartitionStyle::Gpt,
        disk_signature_or_guid: hdr.disk_guid,
        partitions,
        warnings,
        unallocated_regions,
    }
}
