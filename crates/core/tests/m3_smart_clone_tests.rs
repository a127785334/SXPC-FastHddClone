//! M3 智慧克隆整合測試：NTFS Resident/Non-Resident `$Bitmap` 解析、FAT32 空間分析、
//! 小烤大（跳過空白 + 後移 WinRE 擴展 + GUID 重配 + NTFS Boot Sector 同步）、
//! 大烤小（安全縮容 + 尾端資料叢集防截斷攔截）。

use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::BlockDevice;
use fast_hdd_clone_core::engine::{
    execute_smart_clone, plan_smart_clone, BadSectorPolicy, SmartCloneMode, SmartCloneOptions,
};
use fast_hdd_clone_core::fs::{
    analyze_disk_usage, analyze_ntfs_partition, format_fat32, Fat32FormatOptions, FsDetectedKind,
};
use fast_hdd_clone_core::partition::writer::{
    generate_uuid_v4_bytes, write_gpt_table, GptEntrySpec, GUID_BASIC_DATA, GUID_EFI_SYSTEM,
    GUID_MS_RESERVED, GUID_WINRE,
};
use fast_hdd_clone_core::partition::{analyze_partition_table, PartitionCategory};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn temp_img(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sxpc_m3_{}_{}_{}.img",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        name
    ));
    p
}

/// 在指定分割區起點寫入合規之合成 NTFS（BPB + 備份 Boot Sector + MFT #6 `$Bitmap` 含 USA Fixup）。
fn write_synthetic_ntfs(
    dev: &dyn BlockDevice,
    part_start: u64,
    part_size: u64,
    allocated_clusters: &[u64],
    resident_bitmap: bool,
) {
    let bps = 512u64;
    let spc = 8u64; // 4 KiB cluster
    let cluster_size = bps * spc;
    let total_sectors = (part_size / bps) - 1;
    let total_clusters = (total_sectors * bps) / cluster_size;
    let mft_lcn = 2u64;
    let mft_rec_size = 1024usize;

    // 1. Primary & Backup Boot Sector
    let mut boot = [0u8; 512];
    boot[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[11..13].copy_from_slice(&(bps as u16).to_le_bytes());
    boot[13] = spc as u8;
    boot[40..48].copy_from_slice(&total_sectors.to_le_bytes());
    boot[48..56].copy_from_slice(&mft_lcn.to_le_bytes());
    boot[56..64].copy_from_slice(&4u64.to_le_bytes());
    boot[64] = (-10i8) as u8; // 1024B MFT record
    boot[510] = 0x55;
    boot[511] = 0xAA;
    dev.write_at(part_start, &boot).unwrap();
    dev.write_at(part_start + part_size - bps, &boot).unwrap();

    // 2. Build bitmap bytes
    let bm_len = (total_clusters as usize).div_ceil(8);
    let mut bitmap = vec![0u8; bm_len];
    for &c in allocated_clusters {
        let idx = (c / 8) as usize;
        let bit = (c % 8) as u8;
        if idx < bitmap.len() {
            bitmap[idx] |= 1 << bit;
        }
    }

    // 3. Build MFT Record #6 ($Bitmap)
    let mut rec = vec![0u8; mft_rec_size];
    rec[0..4].copy_from_slice(b"FILE");
    let usa_off = 48usize;
    let usa_cnt = 3usize; // USN + 2x512B sectors
    rec[4..6].copy_from_slice(&(usa_off as u16).to_le_bytes());
    rec[6..8].copy_from_slice(&(usa_cnt as u16).to_le_bytes());
    rec[20..22].copy_from_slice(&56u16.to_le_bytes()); // first attribute offset

    let off = 56usize;
    if resident_bitmap {
        assert!(
            24 + bitmap.len() + 60 < mft_rec_size,
            "bitmap too large for resident attr"
        );
        let attr_len = ((24 + bitmap.len()).div_ceil(8)) * 8;
        rec[off..off + 4].copy_from_slice(&0x80u32.to_le_bytes()); // $DATA
        rec[off + 4..off + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        rec[off + 8] = 0; // resident
        rec[off + 9] = 0; // unnamed
        rec[off + 16..off + 20].copy_from_slice(&(bitmap.len() as u32).to_le_bytes());
        rec[off + 20..off + 22].copy_from_slice(&24u16.to_le_bytes());
        rec[off + 24..off + 24 + bitmap.len()].copy_from_slice(&bitmap);
        let end_off = off + attr_len;
        rec[end_off..end_off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    } else {
        let bm_lcn = 10u64;
        let bm_clusters = (bm_len as u64).div_ceil(cluster_size).max(1);
        assert!(bm_clusters <= 127);
        let mut bm_padded = vec![0u8; (bm_clusters * cluster_size) as usize];
        bm_padded[..bitmap.len()].copy_from_slice(&bitmap);
        dev.write_at(part_start + bm_lcn * cluster_size, &bm_padded)
            .unwrap();

        let attr_len = 72usize;
        rec[off..off + 4].copy_from_slice(&0x80u32.to_le_bytes()); // $DATA
        rec[off + 4..off + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        rec[off + 8] = 1; // non-resident
        rec[off + 9] = 0; // unnamed
        rec[off + 32..off + 34].copy_from_slice(&64u16.to_le_bytes()); // run offset
        rec[off + 48..off + 56].copy_from_slice(&(bitmap.len() as u64).to_le_bytes()); // data size
                                                                                       // Run: len_sz=1, off_sz=1 => hdr=0x11
        rec[off + 64] = 0x11;
        rec[off + 65] = bm_clusters as u8;
        rec[off + 66] = bm_lcn as u8;
        rec[off + 67] = 0x00;
        let end_off = off + attr_len;
        rec[end_off..end_off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    }

    // Apply USA fixup to both 512B sectors
    let usn = [0xA5u8, 0x5A];
    rec[usa_off] = usn[0];
    rec[usa_off + 1] = usn[1];
    rec[usa_off + 2] = rec[510];
    rec[usa_off + 3] = rec[511];
    rec[510] = usn[0];
    rec[511] = usn[1];
    rec[usa_off + 4] = rec[1022];
    rec[usa_off + 5] = rec[1023];
    rec[1022] = usn[0];
    rec[1023] = usn[1];

    let rec_off = part_start + mft_lcn * cluster_size + 6 * mft_rec_size as u64;
    dev.write_at(rec_off, &rec).unwrap();
    dev.flush().unwrap();
}

fn mib(n: u64) -> u64 {
    n * 1024 * 1024
}

fn build_gpt_win_layout(
    dev: &dyn BlockDevice,
    efi_mb: u64,
    msr_mb: u64,
    ntfs_mb: u64,
    winre_mb: u64,
) -> (u64, u64, u64) {
    let efi_start = mib(1);
    let msr_start = efi_start + mib(efi_mb);
    let ntfs_start = msr_start + mib(msr_mb);
    let winre_start = ntfs_start + mib(ntfs_mb);
    let disk_guid = generate_uuid_v4_bytes(0x1111_2222);

    let spec = |guid: &str, salt: u64, start: u64, size: u64, name: &str| GptEntrySpec {
        type_guid: guid.to_string(),
        unique_guid: generate_uuid_v4_bytes(salt),
        first_lba: start / 512,
        last_lba: (start + size) / 512 - 1,
        attributes: 0,
        name: name.to_string(),
    };

    write_gpt_table(
        dev,
        disk_guid,
        &[
            spec(GUID_EFI_SYSTEM, 10, efi_start, mib(efi_mb), "EFI"),
            spec(GUID_MS_RESERVED, 20, msr_start, mib(msr_mb), "MSR"),
            spec(GUID_BASIC_DATA, 30, ntfs_start, mib(ntfs_mb), "三鈊系統"),
            spec(GUID_WINRE, 40, winre_start, mib(winre_mb), "WinRE"),
        ],
    )
    .unwrap();

    (ntfs_start, mib(ntfs_mb), winre_start)
}

#[test]
fn ntfs_resident_and_nonresident_bitmap_usage_accurate() {
    let p_res = temp_img("ntfs_res");
    let p_nonres = temp_img("ntfs_nonres");
    let p_fat = temp_img("fat32_usage");

    // 1. Resident NTFS bitmap (4 MiB = 1024 clusters, 128B bitmap)
    let dev_res = FileBlockDevice::create_sized(&p_res, mib(8), 512).unwrap();
    let res_alloc: Vec<u64> = (0..16).chain(100..108).collect();
    write_synthetic_ntfs(&dev_res, mib(1), mib(4), &res_alloc, true);
    let info_res = analyze_ntfs_partition(&dev_res, mib(1), mib(4)).unwrap();
    assert_eq!(info_res.used_clusters, 24);
    assert_eq!(info_res.used_bytes, 24 * 4096);
    assert_eq!(info_res.last_used_cluster, 107);
    assert_eq!(info_res.last_used_byte_end, 108 * 4096);

    // 2. Non-resident NTFS bitmap (48 MiB = 12288 clusters, 1536B bitmap)
    let dev_nr = FileBlockDevice::create_sized(&p_nonres, mib(64), 512).unwrap();
    let nr_alloc: Vec<u64> = (0..256).chain(2048..2064).collect();
    write_synthetic_ntfs(&dev_nr, mib(1), mib(48), &nr_alloc, false);
    let info_nr = analyze_ntfs_partition(&dev_nr, mib(1), mib(48)).unwrap();
    assert_eq!(info_nr.used_clusters, 272);
    assert_eq!(info_nr.used_bytes, 272 * 4096);
    assert_eq!(info_nr.last_used_cluster, 2063);
    assert_eq!(info_nr.last_used_byte_end, 2064 * 4096);

    // 3. FAT32 usage check
    let dev_fat = FileBlockDevice::create_sized(&p_fat, mib(64), 512).unwrap();
    let disk_guid = generate_uuid_v4_bytes(0xFA32);
    write_gpt_table(
        &dev_fat,
        disk_guid,
        &[GptEntrySpec {
            type_guid: GUID_BASIC_DATA.to_string(),
            unique_guid: generate_uuid_v4_bytes(0xFA33),
            first_lba: mib(1) / 512,
            last_lba: mib(49) / 512 - 1,
            attributes: 0,
            name: "FAT32_TEST".to_string(),
        }],
    )
    .unwrap();
    format_fat32(
        &dev_fat,
        mib(1),
        mib(48),
        &Fat32FormatOptions {
            volume_label: "SXPC_FAT".to_string(),
            cluster_size_bytes: None,
        },
    )
    .unwrap();
    let usage = analyze_disk_usage(&dev_fat).unwrap();
    assert_eq!(usage.partitions.len(), 1);
    assert_eq!(usage.partitions[0].fs_kind, FsDetectedKind::Fat32);
    assert!(usage.partitions[0].shrinkable_directly);

    let _ = std::fs::remove_file(&p_res);
    let _ = std::fs::remove_file(&p_nonres);
    let _ = std::fs::remove_file(&p_fat);
}

#[test]
fn smart_clone_small_to_large_relocates_winre_and_expands_ntfs() {
    let src_p = temp_img("s2l_src");
    let dst_p = temp_img("s2l_dst");

    let src = Arc::new(FileBlockDevice::create_sized(&src_p, mib(64), 512).unwrap());
    let (ntfs_start, ntfs_size, winre_start) = build_gpt_win_layout(src.as_ref(), 4, 1, 49, 8);
    let orig_table = analyze_partition_table(src.as_ref()).unwrap();

    // 在 NTFS 前段配置 2 MiB (512 clusters)，並寫入標記資料
    let alloc: Vec<u64> = (0..512).collect();
    write_synthetic_ntfs(src.as_ref(), ntfs_start, ntfs_size, &alloc, false);
    let marker = b"SXPC-SMART-NTFS-DATA-U920A";
    src.write_at(ntfs_start + 32 * 4096, marker).unwrap();

    // 在 WinRE 寫入可驗證的 8 MiB 特徵資料
    let mut winre_payload = vec![0x5Eu8; mib(8) as usize];
    winre_payload[..16].copy_from_slice(b"WINRE-TAIL-MAGIC");
    src.write_at(winre_start, &winre_payload).unwrap();
    src.flush().unwrap();

    let dst = Arc::new(FileBlockDevice::create_sized(&dst_p, mib(128), 512).unwrap());
    let opts = SmartCloneOptions {
        mode: SmartCloneMode::SmallToLarge,
        relocate_trailing_winre: true,
        regenerate_target_disk_guid: true,
        chunk_size: 4 * 1024 * 1024,
        bad_sector_policy: BadSectorPolicy::Abort,
        repair_windows_boot: false,
    };

    let report = execute_smart_clone(
        src.clone(),
        dst.clone(),
        &opts,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();

    assert_eq!(report.effective_mode, SmartCloneMode::SmallToLarge);
    assert!(report.bytes_written < mib(64), "智慧克隆應跳過大量空白");
    assert!(report.free_bytes_skipped > mib(30));
    assert_ne!(report.target_disk_id, orig_table.disk_signature_or_guid);
    assert_eq!(report.expanded_ntfs_partitions.len(), 1);

    let dst_table = analyze_partition_table(dst.as_ref()).unwrap();
    assert_eq!(dst_table.partitions.len(), 4);
    let dst_ntfs = &dst_table.partitions[2];
    let dst_winre = &dst_table.partitions[3];
    assert_eq!(dst_ntfs.name, "三鈊系統");
    assert!(dst_ntfs.size_bytes > ntfs_size, "主 NTFS 應已自動擴展");
    assert_eq!(
        report.expanded_ntfs_partitions,
        vec![(dst_ntfs.start_bytes, dst_ntfs.size_bytes)]
    );
    assert_eq!(dst_winre.category, PartitionCategory::WinRe);
    assert!(dst_winre.alignment.is_aligned());
    assert!(
        dst_winre.start_bytes > mib(110),
        "WinRE 應已平移至 128MiB 尾端"
    );

    // 驗證 NTFS 內容與原始主/備份 Boot Sector TotalSectors 保持一致（供 FSCTL_EXTEND_VOLUME 安全延伸）
    let mut got_marker = vec![0u8; marker.len()];
    dst.read_at(dst_ntfs.start_bytes + 32 * 4096, &mut got_marker)
        .unwrap();
    assert_eq!(got_marker.as_slice(), marker);

    let mut pri_boot = [0u8; 512];
    let mut bak_boot = [0u8; 512];
    dst.read_at(dst_ntfs.start_bytes, &mut pri_boot).unwrap();
    dst.read_at(dst_ntfs.start_bytes + ntfs_size - 512, &mut bak_boot)
        .unwrap();
    let expected_orig_total_secs = (ntfs_size / 512) - 1;
    assert_eq!(
        u64::from_le_bytes(pri_boot[40..48].try_into().unwrap()),
        expected_orig_total_secs
    );
    assert_eq!(
        u64::from_le_bytes(bak_boot[40..48].try_into().unwrap()),
        expected_orig_total_secs
    );

    // 驗證 WinRE 搬移後位元組完全一致
    let mut got_winre = vec![0u8; mib(8) as usize];
    dst.read_at(dst_winre.start_bytes, &mut got_winre).unwrap();
    assert_eq!(got_winre, winre_payload);

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_p);
}

#[test]
fn smart_clone_large_to_small_shrinks_safely_within_used_space() {
    let src_p = temp_img("l2s_src");
    let dst_p = temp_img("l2s_dst");

    // 128 MiB GPT: EFI 4M + MSR 1M + NTFS 100M (used first 16 MiB) + WinRE 8M
    let src = Arc::new(FileBlockDevice::create_sized(&src_p, mib(128), 512).unwrap());
    let (ntfs_start, ntfs_size, winre_start) = build_gpt_win_layout(src.as_ref(), 4, 1, 100, 8);
    let alloc: Vec<u64> = (0..(16 * 256)).collect(); // 16 MiB at front
    write_synthetic_ntfs(src.as_ref(), ntfs_start, ntfs_size, &alloc, false);

    let payload = b"SHRUNK-NTFS-END-CHECK";
    src.write_at(ntfs_start + 15 * mib(1), payload).unwrap();
    let mut winre_buf = vec![0x77u8; mib(8) as usize];
    winre_buf[..12].copy_from_slice(b"WINRE-SHRINK");
    src.write_at(winre_start, &winre_buf).unwrap();
    src.flush().unwrap();

    // 目標僅 64 MiB
    let dst = Arc::new(FileBlockDevice::create_sized(&dst_p, mib(64), 512).unwrap());
    let opts = SmartCloneOptions {
        mode: SmartCloneMode::LargeToSmall,
        relocate_trailing_winre: true,
        regenerate_target_disk_guid: true,
        chunk_size: 4 * 1024 * 1024,
        bad_sector_policy: BadSectorPolicy::Abort,
        repair_windows_boot: false,
    };

    let report = execute_smart_clone(
        src.clone(),
        dst.clone(),
        &opts,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.effective_mode, SmartCloneMode::LargeToSmall);

    let dst_table = analyze_partition_table(dst.as_ref()).unwrap();
    let dst_ntfs = &dst_table.partitions[2];
    let dst_winre = &dst_table.partitions[3];
    assert!(dst_ntfs.size_bytes < ntfs_size);
    assert!(dst_ntfs.size_bytes >= mib(16));
    assert!(dst_ntfs.alignment.is_aligned());
    assert!(dst_winre.alignment.is_aligned());

    let mut got_payload = vec![0u8; payload.len()];
    dst.read_at(dst_ntfs.start_bytes + 15 * mib(1), &mut got_payload)
        .unwrap();
    assert_eq!(got_payload.as_slice(), payload);

    let mut got_winre = vec![0u8; mib(8) as usize];
    dst.read_at(dst_winre.start_bytes, &mut got_winre).unwrap();
    assert_eq!(got_winre, winre_buf);

    let mut pri_boot = [0u8; 512];
    let mut bak_boot = [0u8; 512];
    dst.read_at(dst_ntfs.start_bytes, &mut pri_boot).unwrap();
    dst.read_at(
        dst_ntfs.start_bytes + dst_ntfs.size_bytes - 512,
        &mut bak_boot,
    )
    .unwrap();
    let expected_secs = (dst_ntfs.size_bytes / 512) - 1;
    assert_eq!(
        u64::from_le_bytes(pri_boot[40..48].try_into().unwrap()),
        expected_secs
    );
    assert_eq!(
        u64::from_le_bytes(bak_boot[40..48].try_into().unwrap()),
        expected_secs
    );

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_p);
}

#[test]
fn smart_clone_large_to_small_blocks_tail_clusters_and_oversized_usage() {
    let p_tail = temp_img("l2s_tail");
    let p_full = temp_img("l2s_full");

    // Case A: 僅使用 4 MiB，但尾端 80 MiB 處有已配置叢集 -> 必須攔截，絕不靜默截斷
    let dev_tail = FileBlockDevice::create_sized(&p_tail, mib(128), 512).unwrap();
    let (ntfs_start, ntfs_size, _) = build_gpt_win_layout(&dev_tail, 4, 1, 100, 8);
    let tail_alloc: Vec<u64> = (0..1024).chain(std::iter::once(80 * 256)).collect();
    write_synthetic_ntfs(&dev_tail, ntfs_start, ntfs_size, &tail_alloc, false);

    let opts = SmartCloneOptions {
        mode: SmartCloneMode::LargeToSmall,
        ..SmartCloneOptions::default()
    };
    let plan_tail = plan_smart_clone(&dev_tail, mib(64), 512, &opts).unwrap();
    assert!(!plan_tail.eligible);
    assert!(
        plan_tail
            .blocking_reasons
            .iter()
            .any(|r| r.contains("尾端")),
        "應回報尾端資料叢集攔截原因: {:?}",
        plan_tail.blocking_reasons
    );

    // Case B: 實際已用空間 55 MiB，目標 64 MiB (扣 EFI/MSR/WinRE 剩 ~49 MiB) -> 必須攔截
    let dev_full = FileBlockDevice::create_sized(&p_full, mib(128), 512).unwrap();
    let (ntfs_start2, ntfs_size2, _) = build_gpt_win_layout(&dev_full, 4, 1, 100, 8);
    let full_alloc: Vec<u64> = (0..(55 * 256)).collect();
    write_synthetic_ntfs(&dev_full, ntfs_start2, ntfs_size2, &full_alloc, false);

    let plan_full = plan_smart_clone(&dev_full, mib(64), 512, &opts).unwrap();
    assert!(!plan_full.eligible);
    assert!(
        plan_full
            .blocking_reasons
            .iter()
            .any(|r| r.contains("實際已用空間")),
        "應回報實際已用空間超過容量攔截: {:?}",
        plan_full.blocking_reasons
    );

    let _ = std::fs::remove_file(&p_tail);
    let _ = std::fs::remove_file(&p_full);
}
