//! MBR（含 EBR 擴展/邏輯分割區鏈）唯讀解析器。

use super::alignment::AlignmentStatus;
use super::{
    compute_unallocated_regions, PartitionCategory, PartitionInfo, PartitionStyle,
    PartitionTableInfo,
};
use crate::disk::BlockDevice;
use crate::error::CloneError;
use std::collections::HashSet;

const MBR_ENTRY_OFFSET: usize = 446;
const MBR_ENTRY_SIZE: usize = 16;
const MAX_EBR_DEPTH: usize = 64;

/// 判斷 LBA 0 MBR 內是否包含 Protective GPT 分割區（type 0xEE）。
pub fn is_protective_mbr(mbr: &[u8]) -> bool {
    if mbr.len() < 512 || mbr[510] != 0x55 || mbr[511] != 0xAA {
        return false;
    }
    for i in 0..4 {
        let base = MBR_ENTRY_OFFSET + i * MBR_ENTRY_SIZE;
        if mbr[base + 4] == 0xEE {
            return true;
        }
    }
    false
}

/// 依 MBR 分割區類型碼回傳繁體中文說明與視覺化分類。
pub fn mbr_type_info(part_type: u8) -> (&'static str, PartitionCategory) {
    match part_type {
        0x01 => ("FAT12", PartitionCategory::WindowsData),
        0x04 | 0x06 | 0x0E => ("FAT16", PartitionCategory::WindowsData),
        0x05 | 0x0F | 0x85 => ("擴展分割區 (Extended)", PartitionCategory::Extended),
        0x07 => ("NTFS / exFAT", PartitionCategory::WindowsData),
        0x0B | 0x0C => ("FAT32", PartitionCategory::WindowsData),
        0x17 => ("隱藏 NTFS (復原)", PartitionCategory::WinRe),
        0x27 => ("Windows 復原環境 (WinRE)", PartitionCategory::WinRe),
        0x42 => ("動態磁碟 (LDM)", PartitionCategory::WindowsData),
        0x82 => ("Linux Swap 交換區", PartitionCategory::Swap),
        0x83 => ("Linux 檔案系統 (ext2/3/4)", PartitionCategory::Linux),
        0x8E => ("Linux LVM", PartitionCategory::Linux),
        0xEE => ("GPT 保護性分割區", PartitionCategory::Other),
        0xEF => ("EFI 系統分割區 (ESP)", PartitionCategory::Efi),
        _ => ("其他/未知類型", PartitionCategory::Other),
    }
}

/// 解析 MBR 與 EBR 邏輯分割區鏈。
pub fn parse_mbr(dev: &dyn BlockDevice, mbr: &[u8]) -> Result<PartitionTableInfo, CloneError> {
    if mbr.len() < 512 || mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Err(CloneError::PartitionTableError(
            "MBR 結尾簽章並非 0x55AA".to_string(),
        ));
    }

    let sector_size = dev.logical_sector_size().max(512) as u64;
    let disk_size = dev.size_bytes();

    // MBR Disk Signature 位於 offset 440..444 (little-endian u32)
    let sig = u32::from_le_bytes([mbr[440], mbr[441], mbr[442], mbr[443]]);
    let sig_str = format!("0x{:08X}", sig);

    let mut partitions = Vec::new();
    let mut warnings = Vec::new();
    let mut next_index = 1u32;

    for i in 0..4 {
        let base = MBR_ENTRY_OFFSET + i * MBR_ENTRY_SIZE;
        let status = mbr[base];
        let part_type = mbr[base + 4];
        if part_type == 0 {
            continue;
        }
        let start_lba =
            u32::from_le_bytes([mbr[base + 8], mbr[base + 9], mbr[base + 10], mbr[base + 11]])
                as u64;
        let sector_count = u32::from_le_bytes([
            mbr[base + 12],
            mbr[base + 13],
            mbr[base + 14],
            mbr[base + 15],
        ]) as u64;

        let start_bytes = start_lba.saturating_mul(sector_size);
        let size_bytes = sector_count.saturating_mul(sector_size);
        let (type_label, category) = mbr_type_info(part_type);
        let bootable = status == 0x80;

        partitions.push(PartitionInfo {
            index: next_index,
            name: if matches!(category, PartitionCategory::Extended) {
                format!("擴展容器 #{}", next_index)
            } else {
                format!("主分割區 #{}", next_index)
            },
            type_label: type_label.to_string(),
            start_lba,
            sector_count,
            start_bytes,
            size_bytes,
            bootable,
            alignment: AlignmentStatus::evaluate(start_bytes),
            category,
            is_logical: false,
            type_id: format!("0x{:02X}", part_type),
        });
        next_index += 1;

        if matches!(part_type, 0x05 | 0x0F | 0x85) && start_lba > 0 {
            walk_ebr_chain(
                dev,
                start_lba,
                sector_size,
                disk_size,
                &mut partitions,
                &mut warnings,
                &mut next_index,
            );
        }
    }

    let unallocated_regions =
        compute_unallocated_regions(disk_size, 1024 * 1024, disk_size, &partitions);

    if partitions
        .iter()
        .any(|p| !matches!(p.category, PartitionCategory::Extended) && !p.alignment.is_aligned())
    {
        warnings.push(
            "偵測到未 4K 對齊之分割區，建議於後續版本執行離線 4K 對齊平移以提升 SSD 效能與壽命。"
                .to_string(),
        );
    }

    Ok(PartitionTableInfo {
        style: PartitionStyle::Mbr,
        disk_signature_or_guid: sig_str,
        partitions,
        warnings,
        unallocated_regions,
    })
}

fn walk_ebr_chain(
    dev: &dyn BlockDevice,
    extended_base_lba: u64,
    sector_size: u64,
    disk_size: u64,
    partitions: &mut Vec<PartitionInfo>,
    warnings: &mut Vec<String>,
    next_index: &mut u32,
) {
    let mut current_ebr_lba = extended_base_lba;
    let mut visited = HashSet::new();
    let mut ebr_buf = vec![0u8; sector_size as usize];

    for _depth in 0..MAX_EBR_DEPTH {
        if !visited.insert(current_ebr_lba) {
            warnings.push(format!(
                "偵測到 EBR 擴展分割區循環指標（LBA {}），已安全停止追蹤。",
                current_ebr_lba
            ));
            return;
        }

        let ebr_offset = match current_ebr_lba.checked_mul(sector_size) {
            Some(off) if off.saturating_add(sector_size) <= disk_size => off,
            _ => {
                warnings.push(format!("EBR 指標超出磁碟範圍（LBA {}）。", current_ebr_lba));
                return;
            }
        };

        if let Err(e) = dev.read_at(ebr_offset, &mut ebr_buf) {
            warnings.push(format!("讀取 EBR（LBA {}）失敗：{}", current_ebr_lba, e));
            return;
        }
        if ebr_buf.len() < 512 || ebr_buf[510] != 0x55 || ebr_buf[511] != 0xAA {
            warnings.push(format!("EBR（LBA {}）簽章無效。", current_ebr_lba));
            return;
        }

        // 第一筆為邏輯分割區，start_lba 相對 current_ebr_lba
        let e1 = MBR_ENTRY_OFFSET;
        let t1 = ebr_buf[e1 + 4];
        if t1 != 0 {
            let rel_start = u32::from_le_bytes([
                ebr_buf[e1 + 8],
                ebr_buf[e1 + 9],
                ebr_buf[e1 + 10],
                ebr_buf[e1 + 11],
            ]) as u64;
            let count = u32::from_le_bytes([
                ebr_buf[e1 + 12],
                ebr_buf[e1 + 13],
                ebr_buf[e1 + 14],
                ebr_buf[e1 + 15],
            ]) as u64;
            let abs_lba = current_ebr_lba.saturating_add(rel_start);
            let start_bytes = abs_lba.saturating_mul(sector_size);
            let size_bytes = count.saturating_mul(sector_size);
            let (type_label, category) = mbr_type_info(t1);
            partitions.push(PartitionInfo {
                index: *next_index,
                name: format!("邏輯分割區 #{}", *next_index),
                type_label: type_label.to_string(),
                start_lba: abs_lba,
                sector_count: count,
                start_bytes,
                size_bytes,
                bootable: ebr_buf[e1] == 0x80,
                alignment: AlignmentStatus::evaluate(start_bytes),
                category,
                is_logical: true,
                type_id: format!("0x{:02X}", t1),
            });
            *next_index += 1;
        }

        // 第二筆為下一個 EBR，start_lba 相對 extended_base_lba
        let e2 = MBR_ENTRY_OFFSET + MBR_ENTRY_SIZE;
        let t2 = ebr_buf[e2 + 4];
        if !matches!(t2, 0x05 | 0x0F | 0x85) {
            return;
        }
        let next_rel = u32::from_le_bytes([
            ebr_buf[e2 + 8],
            ebr_buf[e2 + 9],
            ebr_buf[e2 + 10],
            ebr_buf[e2 + 11],
        ]) as u64;
        if next_rel == 0 {
            return;
        }
        current_ebr_lba = extended_base_lba.saturating_add(next_rel);
    }

    warnings.push("EBR 邏輯分割區鏈超過 64 層上限，已安全停止追蹤。".to_string());
}
