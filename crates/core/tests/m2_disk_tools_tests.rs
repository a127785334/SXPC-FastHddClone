//! M2 核心整合測試：磁碟初始化、4K/1MiB 對齊建區、無損 MBR↔GPT 轉換、回溯備份還原與 FAT32 (>32GB) 引擎。

use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::BlockDevice;
use fast_hdd_clone_core::fs::{
    compute_fat32_layout, format_fat32, Fat32FormatOptions, FAT32_MIN_CLUSTERS,
};
use fast_hdd_clone_core::partition::alignment::AlignmentStatus;
use fast_hdd_clone_core::partition::convert::{
    check_gpt_to_mbr, check_mbr_to_gpt, convert_gpt_to_mbr, convert_mbr_to_gpt,
};
use fast_hdd_clone_core::partition::writer::{
    create_aligned_partition, initialize_disk, restore_partition_backup, NewPartitionKind,
    NewPartitionSpec,
};
use fast_hdd_clone_core::partition::{analyze_partition_table, PartitionCategory, PartitionStyle};
use std::path::PathBuf;

fn temp_file(name: &str, ext: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sxpc_m2_{}_{}_{}.{}",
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

fn write_mbr_entry(
    sector: &mut [u8],
    slot: usize,
    boot: u8,
    ptype: u8,
    start_lba: u32,
    count: u32,
) {
    let off = 446 + slot * 16;
    sector[off] = boot;
    sector[off + 4] = ptype;
    sector[off + 8..off + 12].copy_from_slice(&start_lba.to_le_bytes());
    sector[off + 12..off + 16].copy_from_slice(&count.to_le_bytes());
}

#[test]
fn initialize_mbr_and_gpt_and_create_4k_aligned_partitions() {
    let p = temp_file("init_gpt", "img");
    let dev = FileBlockDevice::create_sized(&p, 64 * 1024 * 1024, 512).unwrap();

    // 初始化為 GPT 並建立繁中名稱之 1MiB 對齊分割區
    let t0 = initialize_disk(&dev, PartitionStyle::Gpt).unwrap();
    assert_eq!(t0.style, PartitionStyle::Gpt);
    assert!(t0.partitions.is_empty());

    let p1 = create_aligned_partition(
        &dev,
        &NewPartitionSpec {
            kind: NewPartitionKind::NtfsOrExfat,
            label: "三鈊備份區".to_string(),
            start_bytes: None,
            size_bytes: Some(20 * 1024 * 1024),
            bootable: false,
        },
    )
    .unwrap();
    assert_eq!(p1.alignment, AlignmentStatus::Optimal1MiB);
    assert_eq!(p1.name, "三鈊備份區");

    let p2 = create_aligned_partition(
        &dev,
        &NewPartitionSpec {
            kind: NewPartitionKind::Fat32,
            label: "三鈊工具碟".to_string(),
            start_bytes: None,
            size_bytes: None,
            bootable: false,
        },
    )
    .unwrap();
    assert_eq!(p2.alignment, AlignmentStatus::Optimal1MiB);
    assert_eq!(p2.name, "三鈊工具碟");

    let verified = analyze_partition_table(&dev).unwrap();
    assert_eq!(verified.partitions.len(), 2);
    assert!(!verified.has_misaligned_partitions());

    // 重新初始化為 MBR（應清除前後 GPT 殘留簽章）
    let tm = initialize_disk(&dev, PartitionStyle::Mbr).unwrap();
    assert_eq!(tm.style, PartitionStyle::Mbr);
    assert!(tm.partitions.is_empty());

    let pm1 = create_aligned_partition(
        &dev,
        &NewPartitionSpec {
            kind: NewPartitionKind::Fat32,
            label: "DATA".to_string(),
            start_bytes: None,
            size_bytes: Some(16 * 1024 * 1024),
            bootable: true,
        },
    )
    .unwrap();
    assert_eq!(pm1.alignment, AlignmentStatus::Optimal1MiB);
    assert!(pm1.bootable);

    let _ = std::fs::remove_file(&p);
}

#[test]
fn lossless_mbr_to_gpt_and_back_preserves_every_byte() {
    // 1. MBR（含主 NTFS、主 FAT32、Extended/EBR 邏輯 Linux 分割區）-> GPT -> 回溯還原 MBR
    let p = temp_file("conv_mbr", "img");
    let bak = temp_file("conv_mbr", "sxpcbak");
    let dev = FileBlockDevice::create_sized(&p, 32 * 1024 * 1024, 512).unwrap();

    let mut mbr = [0u8; 512];
    mbr[440..444].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    write_mbr_entry(&mut mbr, 0, 0x80, 0x07, 2048, 8192); // 1MiB..5MiB NTFS
    write_mbr_entry(&mut mbr, 1, 0x00, 0x0C, 10240, 8192); // 5MiB..9MiB FAT32
    write_mbr_entry(&mut mbr, 2, 0x00, 0x0F, 18432, 40960); // Extended
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr).unwrap();

    let mut ebr = [0u8; 512];
    write_mbr_entry(&mut ebr, 0, 0x00, 0x83, 2048, 16384); // abs LBA 20480..36863
    ebr[510] = 0x55;
    ebr[511] = 0xAA;
    dev.write_at(18432 * 512, &ebr).unwrap();

    // 寫入三組獨立特徵資料並模擬 NTFS / FAT32 VBR 簽章
    let mut ntfs_data = vec![0x11u8; 4096];
    ntfs_data[3..11].copy_from_slice(b"NTFS    ");
    dev.write_at(2048 * 512, &ntfs_data).unwrap();

    let mut fat_data = vec![0x22u8; 4096];
    fat_data[82..90].copy_from_slice(b"FAT32   ");
    dev.write_at(10240 * 512, &fat_data).unwrap();

    let linux_data = vec![0x33u8; 4096];
    dev.write_at(20480 * 512, &linux_data).unwrap();
    dev.flush().unwrap();

    let (gpt_tbl, saved) = convert_mbr_to_gpt(&dev, Some(&bak)).unwrap();
    assert!(saved.is_some());
    assert_eq!(gpt_tbl.style, PartitionStyle::Gpt);
    assert_eq!(gpt_tbl.partitions.len(), 3);
    assert_eq!(gpt_tbl.partitions[2].category, PartitionCategory::Linux);

    let mut check1 = vec![0u8; 4096];
    let mut check2 = vec![0u8; 4096];
    let mut check3 = vec![0u8; 4096];
    dev.read_at(2048 * 512, &mut check1).unwrap();
    dev.read_at(10240 * 512, &mut check2).unwrap();
    dev.read_at(20480 * 512, &mut check3).unwrap();
    assert_eq!(check1, ntfs_data);
    assert_eq!(check2, fat_data);
    assert_eq!(check3, linux_data);

    // 測試從回溯備份一鍵還原原 MBR
    let restored = restore_partition_backup(&dev, &bak).unwrap();
    assert_eq!(restored.style, PartitionStyle::Mbr);
    assert_eq!(restored.disk_signature_or_guid, "0x12345678");

    // 2. GPT -> MBR（驗證透過 VBR OEM 正確辨識 0x07 NTFS 與 0x0C FAT32，並清除主/備份 GPT 殘留）
    let (gpt_again, _) = convert_mbr_to_gpt(&dev, None).unwrap();
    assert_eq!(gpt_again.style, PartitionStyle::Gpt);
    let (mbr_back, _) = convert_gpt_to_mbr(&dev, None).unwrap();
    assert_eq!(mbr_back.style, PartitionStyle::Mbr);
    assert_eq!(mbr_back.partitions.len(), 3);
    assert_eq!(mbr_back.partitions[0].type_id, "0x07");
    assert_eq!(mbr_back.partitions[1].type_id, "0x0C");
    assert_eq!(mbr_back.partitions[2].type_id, "0x83");

    // 驗證 LBA 1 (Primary GPT) 與 last_lba (Backup GPT) 已被完全清零
    let mut lba1 = [0xFFu8; 512];
    let mut last = [0xFFu8; 512];
    dev.read_at(512, &mut lba1).unwrap();
    dev.read_at(32 * 1024 * 1024 - 512, &mut last).unwrap();
    assert!(lba1.iter().all(|&b| b == 0));
    assert!(last.iter().all(|&b| b == 0));

    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(&bak);
}

#[test]
fn conversion_safety_blocks_edge_cases() {
    // 1. MBR 分割區侵入 LBA 10 (< 34) 必須攔截
    let p_head = temp_file("edge_head", "img");
    let dev_h = FileBlockDevice::create_sized(&p_head, 8 * 1024 * 1024, 512).unwrap();
    let mut mbr = [0u8; 512];
    write_mbr_entry(&mut mbr, 0, 0x80, 0x07, 10, 4096);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev_h.write_at(0, &mbr).unwrap();
    let rep_h = check_mbr_to_gpt(&dev_h).unwrap();
    assert!(!rep_h.eligible);
    assert!(rep_h
        .blocking_reasons
        .iter()
        .any(|r| r.contains("主 GPT 保留區")));
    let _ = std::fs::remove_file(&p_head);

    // 2. MBR 分割區佔用尾端 10 磁區（侵入 Backup GPT 保留區）必須攔截
    let p_tail = temp_file("edge_tail", "img");
    let total = 8 * 1024 * 1024u64;
    let total_lbas = total / 512;
    let dev_t = FileBlockDevice::create_sized(&p_tail, total, 512).unwrap();
    let mut mbr_t = [0u8; 512];
    write_mbr_entry(
        &mut mbr_t,
        0,
        0x00,
        0x07,
        2048,
        (total_lbas - 2048 - 10) as u32,
    );
    mbr_t[510] = 0x55;
    mbr_t[511] = 0xAA;
    dev_t.write_at(0, &mbr_t).unwrap();
    let rep_t = check_mbr_to_gpt(&dev_t).unwrap();
    assert!(!rep_t.eligible);
    assert!(rep_t
        .blocking_reasons
        .iter()
        .any(|r| r.contains("備份 GPT 保留區")));
    let _ = std::fs::remove_file(&p_tail);

    // 3. GPT 含 5 個資料分割區 -> 禁止轉為 MBR
    let p_five = temp_file("edge_five", "img");
    let dev_5 = FileBlockDevice::create_sized(&p_five, 32 * 1024 * 1024, 512).unwrap();
    initialize_disk(&dev_5, PartitionStyle::Gpt).unwrap();
    for i in 0..5 {
        create_aligned_partition(
            &dev_5,
            &NewPartitionSpec {
                kind: NewPartitionKind::NtfsOrExfat,
                label: format!("P{}", i + 1),
                start_bytes: None,
                size_bytes: Some(2 * 1024 * 1024),
                bootable: false,
            },
        )
        .unwrap();
    }
    let rep_5 = check_gpt_to_mbr(&dev_5).unwrap();
    assert!(!rep_5.eligible);
    assert!(rep_5
        .blocking_reasons
        .iter()
        .any(|r| r.contains("4 個主分割區上限")));
    let _ = std::fs::remove_file(&p_five);
}

#[test]
fn format_fat32_complies_with_spec_and_breaks_32gb_limit() {
    // 1. 驗證大容量布局計算（64 GiB / 1 TiB / 2 TiB）皆嚴格符合 FAT32 規範且資料區 4K 對齊
    for gib in [64u64, 256, 1024, 1900] {
        let size = gib * 1024 * 1024 * 1024;
        let layout = compute_fat32_layout(1024 * 1024, size, 512, None).unwrap();
        assert!(layout.total_clusters >= FAT32_MIN_CLUSTERS);
        assert!(layout.data_is_4k_aligned);
        assert_eq!(layout.cluster_size_bytes, 32768);
        assert!(layout.fat_size_sectors as u64 * 512 >= (layout.total_clusters as u64 + 2) * 4);
    }

    // 2. 實體寫入 64 MiB 虛擬映像檔並逐欄位驗證 BPB / FSInfo / Backup / FAT1==FAT2 / 卷標
    let p = temp_file("fat32_64m", "img");
    let size = 64 * 1024 * 1024u64;
    let dev = FileBlockDevice::create_sized(&p, size, 512).unwrap();

    let rep = format_fat32(
        &dev,
        0,
        size,
        &Fat32FormatOptions {
            volume_label: "sxpc_tool".to_string(),
            cluster_size_bytes: None,
        },
    )
    .unwrap();
    assert!(rep.layout.total_clusters >= FAT32_MIN_CLUSTERS);
    assert!(rep.layout.data_is_4k_aligned);
    assert_eq!(rep.volume_label_ascii, "SXPC_TOOL");

    let mut boot = [0u8; 512];
    let mut bk_boot = [0u8; 512];
    let mut fsinfo = [0u8; 512];
    dev.read_at(0, &mut boot).unwrap();
    dev.read_at(6 * 512, &mut bk_boot).unwrap();
    dev.read_at(512, &mut fsinfo).unwrap();

    assert_eq!(boot, bk_boot);
    assert_eq!(&boot[3..11], b"SXPCFAT3");
    assert_eq!(&boot[82..90], b"FAT32   ");
    assert_eq!(&boot[71..82], b"SXPC_TOOL  ");
    assert_eq!(&boot[510..512], &[0x55, 0xAA]);
    assert_eq!(
        u32::from_le_bytes(fsinfo[0..4].try_into().unwrap()),
        0x4161_5252
    );
    assert_eq!(
        u32::from_le_bytes(fsinfo[484..488].try_into().unwrap()),
        0x6141_7272
    );

    let fat1_off = (rep.layout.reserved_sectors as u64) * 512;
    let fat2_off = fat1_off + (rep.layout.fat_size_sectors as u64) * 512;
    let mut fat1 = [0u8; 12];
    let mut fat2 = [0u8; 12];
    dev.read_at(fat1_off, &mut fat1).unwrap();
    dev.read_at(fat2_off, &mut fat2).unwrap();
    assert_eq!(fat1, fat2);
    assert_eq!(
        u32::from_le_bytes(fat1[0..4].try_into().unwrap()),
        0x0FFF_FFF8
    );
    assert_eq!(
        u32::from_le_bytes(fat1[8..12].try_into().unwrap()),
        0x0FFF_FFFF
    );

    let _ = std::fs::remove_file(&p);
}
