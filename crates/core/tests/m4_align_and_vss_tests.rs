//! M4 整合測試：離線無損 4K 平移（MBR LBA 63 → 4K、NTFS/FAT32 HiddenSectors 同步、
//! GPT 向右反向平移、WAL 斷電中斷續傳恢復、無空間安全攔截）與 OverlayBlockDevice 快照隔離驗證。

use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::overlay_device::{OverlayBlockDevice, VolumeOverlayExtent};
use fast_hdd_clone_core::disk::BlockDevice;
use fast_hdd_clone_core::engine::{
    clone_1to1, execute_smart_clone, BadSectorPolicy, CloneOptions, SmartCloneMode,
    SmartCloneOptions,
};
use fast_hdd_clone_core::fs::FsDetectedKind;
use fast_hdd_clone_core::partition::align_shift::{
    block_offsets, execute_align_shift, plan_align_shift, resume_align_shift_from_journal,
    AlignShiftJournal, AlignShiftOptions, JournalStatus, ShiftDirection,
};
use fast_hdd_clone_core::partition::analyze_partition_table;
use fast_hdd_clone_core::partition::writer::{
    capture_partition_backup, generate_uuid_v4_bytes, write_gpt_table, GptEntrySpec,
    GUID_BASIC_DATA, GUID_EFI_SYSTEM, GUID_WINRE,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use xxhash_rust::xxh3::xxh3_64;

fn temp_file(name: &str, ext: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sxpc_m4_{}_{}_{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        name,
        ext
    ));
    p
}

fn mib(n: u64) -> u64 {
    n * 1024 * 1024
}

fn write_ntfs_boot_and_pattern(dev: &dyn BlockDevice, start: u64, size: u64, seed: u8) -> Vec<u8> {
    let bps = 512u64;
    let spc = 8u64;
    let cluster_size = bps * spc;
    let total_sectors = (size / bps) - 1;
    let hidden_sectors = (start / bps) as u32;

    let mut data = vec![0u8; size as usize];
    for (i, b) in data.iter_mut().enumerate() {
        *b = seed.wrapping_add((i.wrapping_mul(31) >> 8) as u8) ^ (i & 0xFF) as u8;
    }

    // Primary & backup NTFS Boot Sector
    let mut boot = [0u8; 512];
    boot[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[11..13].copy_from_slice(&(bps as u16).to_le_bytes());
    boot[13] = spc as u8;
    boot[28..32].copy_from_slice(&hidden_sectors.to_le_bytes());
    boot[40..48].copy_from_slice(&total_sectors.to_le_bytes());
    boot[48..56].copy_from_slice(&2u64.to_le_bytes());
    boot[64] = (-10i8) as u8;
    boot[510] = 0x55;
    boot[511] = 0xAA;
    data[..512].copy_from_slice(&boot);
    data[size as usize - 512..].copy_from_slice(&boot);

    // 寫入合法 MFT #6 ($Bitmap) 供 smart_clone 測試（使用前 256 clusters）
    let total_clusters = (total_sectors * bps) / cluster_size;
    let bm_len = (total_clusters as usize).div_ceil(8);
    let mut bitmap = vec![0u8; bm_len];
    for c in 0..256.min(total_clusters as usize) {
        bitmap[c / 8] |= 1 << (c % 8);
    }
    let bm_lcn = 10usize;
    let bm_off = bm_lcn * cluster_size as usize;
    data[bm_off..bm_off + bitmap.len()].copy_from_slice(&bitmap);

    let mut rec = vec![0u8; 1024];
    rec[0..4].copy_from_slice(b"FILE");
    rec[4..6].copy_from_slice(&48u16.to_le_bytes());
    rec[6..8].copy_from_slice(&3u16.to_le_bytes());
    rec[20..22].copy_from_slice(&56u16.to_le_bytes());
    rec[56..60].copy_from_slice(&0x80u32.to_le_bytes());
    rec[60..64].copy_from_slice(&72u32.to_le_bytes());
    rec[64] = 1;
    rec[88..90].copy_from_slice(&64u16.to_le_bytes());
    rec[104..112].copy_from_slice(&(bitmap.len() as u64).to_le_bytes());
    rec[120] = 0x11;
    rec[121] = 1;
    rec[122] = bm_lcn as u8;
    rec[123] = 0;
    rec[128..132].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rec[48] = 0xA5;
    rec[49] = 0x5A;
    rec[50] = rec[510];
    rec[51] = rec[511];
    rec[510] = 0xA5;
    rec[511] = 0x5A;
    rec[52] = rec[1022];
    rec[53] = rec[1023];
    rec[1022] = 0xA5;
    rec[1023] = 0x5A;
    let rec_off = 2 * cluster_size as usize + 6 * 1024;
    data[rec_off..rec_off + 1024].copy_from_slice(&rec);

    dev.write_at(start, &data).unwrap();
    dev.flush().unwrap();
    data
}

#[test]
fn align_shift_mbr_lba63_to_4k_and_updates_ntfs_hidden_sectors() {
    let img_p = temp_file("mbr_lba63", "img");
    let jrn_p = temp_file("mbr_lba63", "journal.json");

    let dev = FileBlockDevice::create_sized(&img_p, mib(16), 512).unwrap();
    let old_lba = 63u32;
    let old_start = (old_lba as u64) * 512;
    let part_size = mib(10);
    let sector_count = (part_size / 512) as u32;

    let mut mbr = [0u8; 512];
    mbr[440..444].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    mbr[446] = 0x80;
    mbr[446 + 4] = 0x07;
    mbr[446 + 8..446 + 12].copy_from_slice(&old_lba.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&sector_count.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr).unwrap();

    let orig_data = write_ntfs_boot_and_pattern(&dev, old_start, part_size, 0x33);

    let opts = AlignShiftOptions {
        partition_index: Some(1),
        prefer_1mib: false,
        block_size: mib(2) as usize,
        journal_path: Some(jrn_p.clone()),
    };
    let plan = plan_align_shift(&dev, &opts).unwrap();
    assert!(plan.eligible);
    assert!(!plan.already_aligned);
    assert_eq!(plan.fs_kind, FsDetectedKind::Ntfs);
    assert_eq!(plan.new_start_bytes % 4096, 0);

    let rep = execute_align_shift(&dev, &opts, Arc::new(AtomicBool::new(false)), |_| {}).unwrap();
    assert!(rep.hidden_sectors_updated);
    assert_eq!(rep.new_start_bytes % 4096, 0);

    let table = analyze_partition_table(&dev).unwrap();
    assert_eq!(table.partitions[0].start_bytes, rep.new_start_bytes);
    assert!(table.partitions[0].alignment.is_aligned());

    // 驗證資料完全一致（扣除主/備份 Boot Sector 更新之 HiddenSectors 4 bytes）
    let mut got = vec![0u8; part_size as usize];
    dev.read_at(rep.new_start_bytes, &mut got).unwrap();
    let expected_hidden = (rep.new_start_bytes / 512) as u32;
    assert_eq!(
        u32::from_le_bytes(got[28..32].try_into().unwrap()),
        expected_hidden
    );
    assert_eq!(
        u32::from_le_bytes(
            got[part_size as usize - 512 + 28..part_size as usize - 512 + 32]
                .try_into()
                .unwrap()
        ),
        expected_hidden
    );
    assert_eq!(
        &got[512..part_size as usize - 512],
        &orig_data[512..part_size as usize - 512]
    );

    let _ = fs::remove_file(&img_p);
    let _ = fs::remove_file(&jrn_p);
}

#[test]
fn align_shift_gpt_right_backward_and_wal_crash_recovery() {
    let img_p = temp_file("gpt_wal", "img");
    let jrn_p = temp_file("gpt_wal", "journal.json");
    let stage_p = PathBuf::from(format!("{}.stage", jrn_p.display()));

    let dev = FileBlockDevice::create_sized(&img_p, mib(20), 512).unwrap();
    // 起始 LBA = 2049（非 4K 對齊，向左會扣 512B 但我們直接測試 RightBackward 與 WAL 崩潰恢復）
    let old_start = 2055u64 * 512; // 2055 * 512 = 1_052_160 (mod 4096 = 3584, closest 4K is RIGHT: 2056 * 512 = +512)
    let size = mib(10);
    let new_start = 2056u64 * 512;

    write_gpt_table(
        &dev,
        generate_uuid_v4_bytes(0x5566),
        &[GptEntrySpec {
            type_guid: GUID_BASIC_DATA.to_string(),
            unique_guid: generate_uuid_v4_bytes(0x5567),
            first_lba: old_start / 512,
            last_lba: (old_start + size) / 512 - 1,
            attributes: 0,
            name: "三鈊FAT32".to_string(),
        }],
    )
    .unwrap();

    // 構造合成 FAT32 主/備份 Boot Sector + 測試圖樣資料
    let mut orig_data = vec![0u8; size as usize];
    for (i, b) in orig_data.iter_mut().enumerate() {
        *b = (i.wrapping_mul(17) ^ 0xA5) as u8;
    }
    let mut fat_boot = [0u8; 512];
    fat_boot[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    fat_boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    fat_boot[28..32].copy_from_slice(&((old_start / 512) as u32).to_le_bytes());
    fat_boot[50..52].copy_from_slice(&6u16.to_le_bytes());
    fat_boot[82..90].copy_from_slice(b"FAT32   ");
    fat_boot[510] = 0x55;
    fat_boot[511] = 0xAA;
    orig_data[..512].copy_from_slice(&fat_boot);
    orig_data[6 * 512..7 * 512].copy_from_slice(&fat_boot);
    dev.write_at(old_start, &orig_data).unwrap();
    dev.flush().unwrap();

    // 模擬崩潰在區塊 #2（completed_blocks=2, staged_block_index=Some(2)）：
    // 先搬移前 2 個區塊 (0, 1)，將區塊 #2 正確寫入 stage 檔並故意破壞磁碟上區塊 #2 的目標區域
    let block_size = mib(2);
    let total_blocks = size.div_ceil(block_size);
    for bi in 0..2 {
        let (so, doff, len) = block_offsets(
            old_start,
            new_start,
            size,
            block_size,
            ShiftDirection::RightBackward,
            bi,
        );
        let mut tmp = vec![0u8; len];
        dev.read_at(so, &mut tmp).unwrap();
        dev.write_at(doff, &tmp).unwrap();
    }
    let (s2, d2, l2) = block_offsets(
        old_start,
        new_start,
        size,
        block_size,
        ShiftDirection::RightBackward,
        2,
    );
    let mut staged_b2 = vec![0u8; l2];
    dev.read_at(s2, &mut staged_b2).unwrap();
    let hash_b2 = xxh3_64(&staged_b2);
    fs::write(&stage_p, &staged_b2).unwrap();
    // 模擬寫到一半斷電留下髒資料
    dev.write_at(d2, &vec![0xFFu8; l2]).unwrap();
    dev.flush().unwrap();

    let journal = AlignShiftJournal {
        version: 1,
        disk_size_bytes: dev.size_bytes(),
        logical_sector_size: 512,
        style: fast_hdd_clone_core::partition::PartitionStyle::Gpt,
        partition_index: 1,
        fs_kind: FsDetectedKind::Fat32,
        old_start_bytes: old_start,
        new_start_bytes: new_start,
        size_bytes: size,
        direction: ShiftDirection::RightBackward,
        block_size,
        total_blocks,
        completed_blocks: 2,
        staged_block_index: Some(2),
        staged_block_xxh3: Some(hash_b2),
        staging_file: stage_p.clone(),
        pt_backup: capture_partition_backup(&dev).unwrap(),
        status: JournalStatus::InProgress,
    };
    fs::write(&jrn_p, serde_json::to_string_pretty(&journal).unwrap()).unwrap();

    let rep =
        resume_align_shift_from_journal(&dev, &jrn_p, Arc::new(AtomicBool::new(false)), |_| {})
            .unwrap();
    assert_eq!(rep.resumed_from_block, 2);
    assert_eq!(rep.new_start_bytes, new_start);
    assert!(rep.hidden_sectors_updated);
    assert!(!stage_p.exists(), "完成後應清除 WAL stage 檔");

    let table = analyze_partition_table(&dev).unwrap();
    assert_eq!(table.partitions[0].name, "三鈊FAT32");
    assert_eq!(table.partitions[0].start_bytes, new_start);
    assert!(table.partitions[0].alignment.is_aligned());

    let mut got = vec![0u8; size as usize];
    dev.read_at(new_start, &mut got).unwrap();
    let expected_hidden = (new_start / 512) as u32;
    assert_eq!(
        u32::from_le_bytes(got[28..32].try_into().unwrap()),
        expected_hidden
    );
    assert_eq!(
        u32::from_le_bytes(got[6 * 512 + 28..6 * 512 + 32].try_into().unwrap()),
        expected_hidden
    );
    // 比對除主/備份 Boot Sector 的所有資料位元組（證明崩潰前暫存的區塊 #2 100% 救回）
    assert_eq!(&got[512..6 * 512], &orig_data[512..6 * 512]);
    assert_eq!(&got[7 * 512..], &orig_data[7 * 512..]);

    let _ = fs::remove_file(&img_p);
    let _ = fs::remove_file(&jrn_p);
    let _ = fs::remove_file(&stage_p);
}

#[test]
fn align_shift_blocks_when_no_adjacent_space() {
    let img_p = temp_file("gpt_blocked", "img");
    let dev = FileBlockDevice::create_sized(&img_p, mib(16), 512).unwrap();
    // 緊鄰三個分割區，中間分割區未對齊且前後完全沒有剩餘空間
    let p1_start = mib(1);
    let p1_size = mib(2) + 512; // 尾端落在非 4K 邊界
    let p2_start = p1_start + p1_size;
    let p2_size = mib(4);
    let p3_start = p2_start + p2_size;
    let p3_size = mib(2);
    write_gpt_table(
        &dev,
        generate_uuid_v4_bytes(0x7777),
        &[
            GptEntrySpec {
                type_guid: GUID_EFI_SYSTEM.to_string(),
                unique_guid: generate_uuid_v4_bytes(1),
                first_lba: p1_start / 512,
                last_lba: (p1_start + p1_size) / 512 - 1,
                attributes: 0,
                name: "P1".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_BASIC_DATA.to_string(),
                unique_guid: generate_uuid_v4_bytes(2),
                first_lba: p2_start / 512,
                last_lba: (p2_start + p2_size) / 512 - 1,
                attributes: 0,
                name: "P2_TIGHT".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_WINRE.to_string(),
                unique_guid: generate_uuid_v4_bytes(3),
                first_lba: p3_start / 512,
                last_lba: (p3_start + p3_size) / 512 - 1,
                attributes: 0,
                name: "P3".to_string(),
            },
        ],
    )
    .unwrap();

    let plan = plan_align_shift(
        &dev,
        &AlignShiftOptions {
            partition_index: Some(2),
            prefer_1mib: false,
            block_size: mib(1) as usize,
            journal_path: None,
        },
    )
    .unwrap();
    assert!(!plan.eligible);
    assert!(plan.blocking_reasons.iter().any(|r| r.contains("空間不足")));

    let _ = fs::remove_file(&img_p);
}

#[test]
fn overlay_device_feeds_frozen_snapshot_to_1to1_and_smart_clone() {
    let base_p = temp_file("ov_base", "img");
    let snap_p = temp_file("ov_snap", "img");
    let dst1_p = temp_file("ov_dst_1to1", "img");
    let dst2_p = temp_file("ov_dst_smart", "img");

    let base = Arc::new(FileBlockDevice::create_sized(&base_p, mib(24), 512).unwrap());
    let efi_start = mib(1);
    let ntfs_start = mib(5);
    let ntfs_size = mib(12);
    let winre_start = mib(17);

    write_gpt_table(
        base.as_ref(),
        generate_uuid_v4_bytes(0x9001),
        &[
            GptEntrySpec {
                type_guid: GUID_EFI_SYSTEM.to_string(),
                unique_guid: generate_uuid_v4_bytes(11),
                first_lba: efi_start / 512,
                last_lba: (efi_start + mib(4)) / 512 - 1,
                attributes: 0,
                name: "EFI".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_BASIC_DATA.to_string(),
                unique_guid: generate_uuid_v4_bytes(12),
                first_lba: ntfs_start / 512,
                last_lba: (ntfs_start + ntfs_size) / 512 - 1,
                attributes: 0,
                name: "三鈊OS".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_WINRE.to_string(),
                unique_guid: generate_uuid_v4_bytes(13),
                first_lba: winre_start / 512,
                last_lba: (winre_start + mib(4)) / 512 - 1,
                attributes: 0,
                name: "WinRE".to_string(),
            },
        ],
    )
    .unwrap();
    base.write_at(efi_start, b"EFI-BASE-MARKER").unwrap();
    base.write_at(winre_start, b"WINRE-BASE-MARKER").unwrap();

    // 建立乾淨凍結快照（代表 VSS 建立當下）
    let snap = Arc::new(FileBlockDevice::create_sized(&snap_p, ntfs_size, 512).unwrap());
    let frozen_ntfs = write_ntfs_boot_and_pattern(snap.as_ref(), 0, ntfs_size, 0x44);

    // 故意將底層磁碟 NTFS 區改寫成「運作中已異動」的髒資料
    base.write_at(ntfs_start, &vec![0xEEu8; ntfs_size as usize])
        .unwrap();
    base.flush().unwrap();

    let overlay: Arc<dyn BlockDevice> = Arc::new(
        OverlayBlockDevice::new(
            base.clone(),
            vec![VolumeOverlayExtent {
                disk_start_bytes: ntfs_start,
                length_bytes: ntfs_size,
                device: snap.clone(),
                label: "VSS_NTFS".to_string(),
            }],
        )
        .unwrap(),
    );

    // 驗證跨邊界讀取
    let mut cross = vec![0u8; 8192];
    overlay.read_at(ntfs_start - 4096, &mut cross).unwrap();
    assert_eq!(&cross[4096..4096 + 11], &frozen_ntfs[..11]);

    // 1. 1:1 對烤應取得凍結快照 + 底層 EFI/WinRE
    let dst1 = Arc::new(FileBlockDevice::create_sized(&dst1_p, mib(24), 512).unwrap());
    clone_1to1(
        Arc::clone(&overlay),
        Arc::clone(&dst1) as Arc<dyn BlockDevice>,
        &CloneOptions::default(),
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();
    let mut got_ntfs1 = vec![0u8; 1024];
    dst1.read_at(ntfs_start + 32 * 4096, &mut got_ntfs1)
        .unwrap();
    assert_eq!(got_ntfs1, frozen_ntfs[32 * 4096..32 * 4096 + 1024]);
    let mut got_efi = [0u8; 15];
    dst1.read_at(efi_start, &mut got_efi).unwrap();
    assert_eq!(&got_efi, b"EFI-BASE-MARKER");

    // 2. 智慧克隆（小烤大 40MiB）也應取得凍結快照並後移 WinRE
    let dst2 = Arc::new(FileBlockDevice::create_sized(&dst2_p, mib(40), 512).unwrap());
    let rep2 = execute_smart_clone(
        overlay,
        Arc::clone(&dst2) as Arc<dyn BlockDevice>,
        &SmartCloneOptions {
            mode: SmartCloneMode::SmallToLarge,
            relocate_trailing_winre: true,
            regenerate_target_disk_guid: true,
            chunk_size: mib(2) as usize,
            bad_sector_policy: BadSectorPolicy::Abort,
            repair_windows_boot: false,
        },
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();
    assert_eq!(rep2.effective_mode, SmartCloneMode::SmallToLarge);
    let t2 = analyze_partition_table(dst2.as_ref()).unwrap();
    let mut got_ntfs2 = vec![0u8; 1024];
    dst2.read_at(t2.partitions[1].start_bytes + 32 * 4096, &mut got_ntfs2)
        .unwrap();
    assert_eq!(got_ntfs2, frozen_ntfs[32 * 4096..32 * 4096 + 1024]);
    let mut got_winre = [0u8; 17];
    dst2.read_at(t2.partitions[2].start_bytes, &mut got_winre)
        .unwrap();
    assert_eq!(&got_winre, b"WINRE-BASE-MARKER");

    let _ = fs::remove_file(&base_p);
    let _ = fs::remove_file(&snap_p);
    let _ = fs::remove_file(&dst1_p);
    let _ = fs::remove_file(&dst2_p);
}
