//! 無損 MBR ↔ GPT 分割表轉換引擎（含轉換前安全預檢與自動回溯備份）。

use super::writer::{
    capture_partition_backup, generate_uuid_v4_bytes, gpt_layout_bounds, save_partition_backup,
    write_gpt_table, GptEntrySpec, GPT_NUM_ENTRIES, GUID_BASIC_DATA, GUID_EFI_SYSTEM,
    GUID_LINUX_FS, GUID_LINUX_SWAP, GUID_WINRE,
};
use super::{
    analyze_partition_table, PartitionCategory, PartitionInfo, PartitionStyle, PartitionTableInfo,
};
use crate::disk::BlockDevice;
use crate::error::CloneError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 轉換前安全可行性預檢報告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversionReport {
    pub from: PartitionStyle,
    pub to: PartitionStyle,
    pub eligible: bool,
    pub blocking_reasons: Vec<String>,
    pub warnings: Vec<String>,
    pub partitions_to_preserve: Vec<PartitionInfo>,
}

/// 檢查 MBR 磁碟是否符合無損轉換為 GPT 之條件。
pub fn check_mbr_to_gpt(dev: &dyn BlockDevice) -> Result<ConversionReport, CloneError> {
    let table = analyze_partition_table(dev)?;
    let mut blocking = Vec::new();
    let mut warnings = Vec::new();

    if table.style != PartitionStyle::Mbr {
        blocking.push(format!(
            "來源磁碟目前格式為 {}，僅 MBR 磁碟可轉換為 GPT。",
            table.style.label_zh()
        ));
        return Ok(ConversionReport {
            from: table.style,
            to: PartitionStyle::Gpt,
            eligible: false,
            blocking_reasons: blocking,
            warnings,
            partitions_to_preserve: Vec::new(),
        });
    }

    let sector_size = dev.logical_sector_size().max(512) as u64;
    let total_lbas = dev.size_bytes() / sector_size;
    let (_, first_usable, last_usable, _) = gpt_layout_bounds(total_lbas, sector_size)?;

    let mut preserved: Vec<PartitionInfo> = table
        .partitions
        .into_iter()
        .filter(|p| !matches!(p.category, PartitionCategory::Extended) && p.size_bytes > 0)
        .collect();
    preserved.sort_by_key(|p| p.start_lba);

    if preserved.len() > GPT_NUM_ENTRIES as usize {
        blocking.push(format!(
            "分割區總數（{}）超過 GPT 標準上限 {}。",
            preserved.len(),
            GPT_NUM_ENTRIES
        ));
    }

    for i in 0..preserved.len() {
        let p = &preserved[i];
        let end_lba = p.start_lba.saturating_add(p.sector_count.saturating_sub(1));
        if p.start_lba < first_usable {
            blocking.push(format!(
                "分割區 #{} ({}) 起始 LBA {} 侵入主 GPT 保留區（須 ≥ {}）。",
                p.index, p.name, p.start_lba, first_usable
            ));
        }
        if end_lba > last_usable {
            blocking.push(format!(
                "分割區 #{} ({}) 結尾 LBA {} 侵入備份 GPT 保留區（須 ≤ {}）。",
                p.index, p.name, end_lba, last_usable
            ));
        }
        if i > 0 {
            let prev = &preserved[i - 1];
            let prev_end = prev
                .start_lba
                .saturating_add(prev.sector_count.saturating_sub(1));
            if p.start_lba <= prev_end {
                blocking.push(format!(
                    "偵測到分割區範圍重疊：#{} (結尾 {}) 與 #{} (起始 {})。",
                    prev.index, prev_end, p.index, p.start_lba
                ));
            }
        }
    }

    let has_boot = preserved.iter().any(|p| p.bootable);
    let has_efi = preserved
        .iter()
        .any(|p| matches!(p.category, PartitionCategory::Efi));
    if has_boot && !has_efi {
        warnings.push(
            "偵測到此磁碟含傳統 BIOS 開機 (Active) 分割區但無 EFI (ESP) 分割區；轉換為 GPT 後若作為 Windows UEFI 開機碟，需另建立 ESP 並執行 bcdboot 重建 UEFI 引導。"
                .to_string(),
        );
    }

    if preserved.iter().any(|p| p.is_logical) {
        warnings.push(
            "MBR 內之邏輯分割區 (EBR) 將在 GPT 中無損升級為獨立標準分割區，資料位元組完全不變。"
                .to_string(),
        );
    }

    Ok(ConversionReport {
        from: PartitionStyle::Mbr,
        to: PartitionStyle::Gpt,
        eligible: blocking.is_empty(),
        blocking_reasons: blocking,
        warnings,
        partitions_to_preserve: preserved,
    })
}

/// 檢查 GPT 磁碟是否符合無損轉換為 MBR 之條件。
pub fn check_gpt_to_mbr(dev: &dyn BlockDevice) -> Result<ConversionReport, CloneError> {
    let table = analyze_partition_table(dev)?;
    let mut blocking = Vec::new();
    let mut warnings = Vec::new();

    if table.style != PartitionStyle::Gpt {
        blocking.push(format!(
            "來源磁碟目前格式為 {}，僅 GPT 磁碟可轉換為 MBR。",
            table.style.label_zh()
        ));
        return Ok(ConversionReport {
            from: table.style,
            to: PartitionStyle::Mbr,
            eligible: false,
            blocking_reasons: blocking,
            warnings,
            partitions_to_preserve: Vec::new(),
        });
    }

    let mut preserved = Vec::new();
    let mut skipped_msr = 0usize;
    for p in table.partitions {
        if matches!(p.category, PartitionCategory::Msr) {
            skipped_msr += 1;
            continue;
        }
        if p.size_bytes > 0 {
            preserved.push(p);
        }
    }
    preserved.sort_by_key(|p| p.start_lba);

    if skipped_msr > 0 {
        warnings.push(format!(
            "GPT 專屬之 Microsoft 保留區 (MSR，共 {} 個) 在 MBR 中不存在，轉換時將安全略過。",
            skipped_msr
        ));
    }

    if preserved.len() > 4 {
        blocking.push(format!(
            "有效分割區數量（{}）超過 MBR 4 個主分割區上限；請先合併或備份移除多餘分割區。",
            preserved.len()
        ));
    }

    for p in &preserved {
        if p.start_lba > u32::MAX as u64 || p.sector_count > u32::MAX as u64 {
            blocking.push(format!(
                "分割區 #{} ({}) 超出 MBR 32 位元 LBA 定址上限（2 TiB），禁止轉為 MBR 以免資料遺失。",
                p.index, p.name
            ));
        }
    }

    Ok(ConversionReport {
        from: PartitionStyle::Gpt,
        to: PartitionStyle::Mbr,
        eligible: blocking.is_empty(),
        blocking_reasons: blocking,
        warnings,
        partitions_to_preserve: preserved,
    })
}

fn map_mbr_type_to_gpt_guid(type_id: &str) -> &'static str {
    match type_id.to_ascii_uppercase().as_str() {
        "0XEF" => GUID_EFI_SYSTEM,
        "0X17" | "0X27" => GUID_WINRE,
        "0X83" | "0X8E" => GUID_LINUX_FS,
        "0X82" => GUID_LINUX_SWAP,
        _ => GUID_BASIC_DATA,
    }
}

/// 檢視分割區首磁區 (VBR) OEM 識別字串，以區分 FAT32 (`0x0C`) 與 NTFS/exFAT (`0x07`)。
fn detect_mbr_type_from_partition(dev: &dyn BlockDevice, p: &PartitionInfo) -> u8 {
    match p.category {
        PartitionCategory::Efi => return 0xEF,
        PartitionCategory::WinRe => return 0x27,
        PartitionCategory::Linux => return 0x83,
        PartitionCategory::Swap => return 0x82,
        _ => {}
    }

    let mut vbr = vec![0u8; dev.logical_sector_size().max(512) as usize];
    if dev.read_at(p.start_bytes, &mut vbr).is_ok() && vbr.len() >= 90 {
        if &vbr[82..90] == b"FAT32   " {
            return 0x0C;
        }
        if &vbr[3..11] == b"NTFS    " || &vbr[3..11] == b"EXFAT   " {
            return 0x07;
        }
        if &vbr[54..62] == b"FAT16   " {
            return 0x0E;
        }
    }
    0x07
}

/// 執行無損 MBR → GPT 轉換（若提供 `backup_path`，轉換前自動儲存可驗證回溯備份）。
pub fn convert_mbr_to_gpt(
    dev: &dyn BlockDevice,
    backup_path: Option<&Path>,
) -> Result<(PartitionTableInfo, Option<PathBuf>), CloneError> {
    let report = check_mbr_to_gpt(dev)?;
    if !report.eligible {
        return Err(CloneError::SafetyBlocked(format!(
            "無法無損轉換 MBR → GPT：\n• {}",
            report.blocking_reasons.join("\n• ")
        )));
    }

    let saved_path = if let Some(bp) = backup_path {
        let bak = capture_partition_backup(dev)?;
        save_partition_backup(&bak, bp)?;
        Some(bp.to_path_buf())
    } else {
        None
    };

    let mut entries = Vec::with_capacity(report.partitions_to_preserve.len());
    for p in &report.partitions_to_preserve {
        let end_lba = p.start_lba.saturating_add(p.sector_count.saturating_sub(1));
        entries.push(GptEntrySpec {
            type_guid: map_mbr_type_to_gpt_guid(&p.type_id).to_string(),
            unique_guid: generate_uuid_v4_bytes(p.start_lba),
            first_lba: p.start_lba,
            last_lba: end_lba,
            attributes: 0,
            name: p.name.clone(),
        });
    }

    let disk_guid = generate_uuid_v4_bytes(0x4D32_4750);
    let updated = write_gpt_table(dev, disk_guid, &entries)?;
    Ok((updated, saved_path))
}

/// 執行無損 GPT → MBR 轉換（自動清除主/備份 GPT 殘留並於指定路徑儲存回溯備份）。
pub fn convert_gpt_to_mbr(
    dev: &dyn BlockDevice,
    backup_path: Option<&Path>,
) -> Result<(PartitionTableInfo, Option<PathBuf>), CloneError> {
    let report = check_gpt_to_mbr(dev)?;
    if !report.eligible {
        return Err(CloneError::SafetyBlocked(format!(
            "無法無損轉換 GPT → MBR：\n• {}",
            report.blocking_reasons.join("\n• ")
        )));
    }

    let saved_path = if let Some(bp) = backup_path {
        let bak = capture_partition_backup(dev)?;
        save_partition_backup(&bak, bp)?;
        Some(bp.to_path_buf())
    } else {
        None
    };

    let sector_size = dev.logical_sector_size().max(512) as u64;
    let total_lbas = dev.size_bytes() / sector_size;
    let (array_sectors, _, _, backup_entries_lba) = gpt_layout_bounds(total_lbas, sector_size)?;

    let mut mbr = vec![0u8; sector_size as usize];
    // 保留原 LBA 0 開機碼區域（若為標準 Protective MBR 僅含零也沒關係），重寫簽章與分割表
    let _ = dev.read_at(0, &mut mbr);
    mbr[440..512].fill(0);

    let guid = generate_uuid_v4_bytes(0x4732_4D42);
    let mut sig = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
    if sig == 0 {
        sig = 0x5358_4D42;
    }
    mbr[440..444].copy_from_slice(&sig.to_le_bytes());

    let mut marked_active = false;
    for (slot, p) in report.partitions_to_preserve.iter().enumerate() {
        let ptype = detect_mbr_type_from_partition(dev, p);
        let is_boot = if !marked_active && matches!(ptype, 0x07 | 0x0C | 0xEF) {
            marked_active = true;
            true
        } else {
            p.bootable
        };

        let off = 446 + slot * 16;
        mbr[off] = if is_boot { 0x80 } else { 0x00 };
        mbr[off + 1] = 0xFE;
        mbr[off + 2] = 0xFF;
        mbr[off + 3] = 0xFF;
        mbr[off + 4] = ptype;
        mbr[off + 5] = 0xFE;
        mbr[off + 6] = 0xFF;
        mbr[off + 7] = 0xFF;
        mbr[off + 8..off + 12].copy_from_slice(&(p.start_lba as u32).to_le_bytes());
        mbr[off + 12..off + 16].copy_from_slice(&(p.sector_count as u32).to_le_bytes());
    }
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    // 清除主 GPT (LBA 1..array) 與尾端備份 GPT，防止 Windows/UEFI 誤判為損壞 GPT
    let clear_primary = vec![0u8; ((1 + array_sectors) * sector_size) as usize];
    let clear_backup = vec![0u8; ((array_sectors + 1) * sector_size) as usize];

    dev.write_at(0, &mbr)?;
    dev.write_at(sector_size, &clear_primary)?;
    dev.write_at(backup_entries_lba * sector_size, &clear_backup)?;
    dev.flush()?;

    let updated = analyze_partition_table(dev)?;
    Ok((updated, saved_path))
}
