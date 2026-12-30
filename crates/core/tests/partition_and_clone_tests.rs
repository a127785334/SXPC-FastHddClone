//! 核心引擎整合測試：MBR/GPT/EBR 解析、4K 對齊、備份 GPT 回退、1:1 極速對烤、壞軌注入與安全防護。

use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::{BlockDevice, BusType, DiskInfo, SmartHealthStatus};
use fast_hdd_clone_core::engine::{
    clone_1to1, validate_clone_safety, BadSectorPolicy, CloneOptions,
};
use fast_hdd_clone_core::partition::alignment::AlignmentStatus;
use fast_hdd_clone_core::partition::{analyze_partition_table, PartitionCategory, PartitionStyle};
use fast_hdd_clone_core::CloneError;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn temp_img(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sxpc_test_{}_{}_{}.img",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        name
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

fn parse_guid_le(s: &str) -> [u8; 16] {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    let raw: Vec<u8> = (0..16)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
        .collect();
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    out[4..6].copy_from_slice(&[raw[5], raw[4]]);
    out[6..8].copy_from_slice(&[raw[7], raw[6]]);
    out[8..16].copy_from_slice(&raw[8..16]);
    out
}

fn build_gpt_image(path: &PathBuf, total_bytes: u64, corrupt_primary: bool) {
    let dev = FileBlockDevice::create_sized(path, total_bytes, 512).unwrap();
    let total_lbas = total_bytes / 512;

    // Protective MBR (LBA 0)
    let mut pmbr = [0u8; 512];
    write_mbr_entry(&mut pmbr, 0, 0x00, 0xEE, 1, (total_lbas - 1) as u32);
    pmbr[510] = 0x55;
    pmbr[511] = 0xAA;
    dev.write_at(0, &pmbr).unwrap();

    // GPT 分割區陣列（128 筆 * 128 bytes = 16 KiB = 32 磁區）
    let num_entries: u32 = 128;
    let entry_size: u32 = 128;
    let mut entries = vec![0u8; (num_entries * entry_size) as usize];

    let specs: [(&str, u64, u64, &str); 4] = [
        (
            "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
            2048,
            4095,
            "EFI System",
        ),
        ("e3c9e316-0b5c-4db8-817d-f92df00215ae", 4096, 6143, "MSR"),
        (
            "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
            6144,
            16383,
            "三鈊系統碟",
        ),
        (
            "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
            16384,
            20479,
            "WinRE 復原",
        ),
    ];

    for (idx, (type_guid, first, last, name)) in specs.iter().enumerate() {
        let off = idx * 128;
        entries[off..off + 16].copy_from_slice(&parse_guid_le(type_guid));
        let unique = [idx as u8 + 1; 16];
        entries[off + 16..off + 32].copy_from_slice(&unique);
        entries[off + 32..off + 40].copy_from_slice(&first.to_le_bytes());
        entries[off + 40..off + 48].copy_from_slice(&last.to_le_bytes());
        for (u_idx, cu) in name.encode_utf16().take(36).enumerate() {
            let p = off + 56 + u_idx * 2;
            entries[p..p + 2].copy_from_slice(&cu.to_le_bytes());
        }
    }

    let array_crc = crc32fast::hash(&entries);
    let disk_guid = parse_guid_le("11223344-5566-7788-99aa-bbccddeeff00");

    let make_header = |my_lba: u64, alt_lba: u64, entries_lba: u64| -> [u8; 512] {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(total_lbas - 34).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&num_entries.to_le_bytes());
        h[84..88].copy_from_slice(&entry_size.to_le_bytes());
        h[88..92].copy_from_slice(&array_crc.to_le_bytes());
        let h_crc = crc32fast::hash(&h[..92]);
        h[16..20].copy_from_slice(&h_crc.to_le_bytes());
        h
    };

    let primary_lba = 1u64;
    let backup_lba = total_lbas - 1;
    let primary_entries_lba = 2u64;
    let backup_entries_lba = total_lbas - 33;

    let mut primary_hdr = make_header(primary_lba, backup_lba, primary_entries_lba);
    if corrupt_primary {
        primary_hdr[16] ^= 0xFF; // 刻意破壞主表頭 CRC32
    }
    let backup_hdr = make_header(backup_lba, primary_lba, backup_entries_lba);

    dev.write_at(primary_lba * 512, &primary_hdr).unwrap();
    dev.write_at(primary_entries_lba * 512, &entries).unwrap();
    dev.write_at(backup_entries_lba * 512, &entries).unwrap();
    dev.write_at(backup_lba * 512, &backup_hdr).unwrap();
    dev.flush().unwrap();
}

#[test]
fn parses_mbr_ebr_and_detects_4k_misalignment() {
    let p = temp_img("mbr_ebr");
    let total = 32 * 1024 * 1024u64;
    let dev = FileBlockDevice::create_sized(&p, total, 512).unwrap();

    let mut mbr = [0u8; 512];
    mbr[440..444].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());
    // 主分割區 1：LBA 63（傳統 XP / Ghost 未對齊）
    write_mbr_entry(&mut mbr, 0, 0x80, 0x07, 63, 4096);
    // 主分割區 2：FAT32 at LBA 6144（1MiB 最佳對齊）
    write_mbr_entry(&mut mbr, 1, 0x00, 0x0C, 6144, 4096);
    // 主分割區 3：Extended at LBA 12288
    write_mbr_entry(&mut mbr, 2, 0x00, 0x0F, 12288, 20000);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr).unwrap();

    // EBR 1 at LBA 12288 -> 邏輯分割區 rel_start=2048 (abs=14336, 7MiB 最佳對齊)
    let mut ebr = [0u8; 512];
    write_mbr_entry(&mut ebr, 0, 0x00, 0x83, 2048, 8192);
    ebr[510] = 0x55;
    ebr[511] = 0xAA;
    dev.write_at(12288 * 512, &ebr).unwrap();

    let info = analyze_partition_table(&dev).unwrap();
    let _ = std::fs::remove_file(&p);

    assert_eq!(info.style, PartitionStyle::Mbr);
    assert_eq!(info.disk_signature_or_guid, "0xDEADBEEF");
    assert_eq!(info.partitions.len(), 4); // 2 primary + 1 extended + 1 logical
    assert!(info.has_misaligned_partitions());
    assert!(matches!(
        info.partitions[0].alignment,
        AlignmentStatus::Misaligned { .. }
    ));
    assert!(info.partitions[0].bootable);
    assert_eq!(info.partitions[1].alignment, AlignmentStatus::Optimal1MiB);
    assert!(info.partitions[3].is_logical);
    assert_eq!(info.partitions[3].category, PartitionCategory::Linux);
    assert_eq!(info.partitions[3].alignment, AlignmentStatus::Optimal1MiB);
}

#[test]
fn parses_gpt_with_zhtw_names_and_backup_fallback() {
    let p_good = temp_img("gpt_good");
    build_gpt_image(&p_good, 16 * 1024 * 1024, false);
    let dev = FileBlockDevice::open_readonly(&p_good, 512).unwrap();
    let info = analyze_partition_table(&dev).unwrap();
    let _ = std::fs::remove_file(&p_good);

    assert_eq!(info.style, PartitionStyle::Gpt);
    assert_eq!(info.partitions.len(), 4);
    assert_eq!(info.partitions[2].name, "三鈊系統碟");
    assert_eq!(info.partitions[3].category, PartitionCategory::WinRe);
    assert!(!info.has_misaligned_partitions());
    assert!(info.warnings.is_empty());

    // 損壞主 GPT 表頭 -> 自動回退備份 GPT
    let p_bad = temp_img("gpt_backup");
    build_gpt_image(&p_bad, 16 * 1024 * 1024, true);
    let dev2 = FileBlockDevice::open_readonly(&p_bad, 512).unwrap();
    let info2 = analyze_partition_table(&dev2).unwrap();
    let _ = std::fs::remove_file(&p_bad);

    assert_eq!(info2.style, PartitionStyle::Gpt);
    assert_eq!(info2.partitions.len(), 4);
    assert_eq!(info2.partitions[2].name, "三鈊系統碟");
    assert!(info2.warnings.iter().any(|w| w.contains("備份 GPT")));
}

#[test]
fn detects_uninitialized_disk() {
    let p = temp_img("uninit");
    let dev = FileBlockDevice::create_sized(&p, 4 * 1024 * 1024, 512).unwrap();
    let info = analyze_partition_table(&dev).unwrap();
    let _ = std::fs::remove_file(&p);

    assert_eq!(info.style, PartitionStyle::Uninitialized);
    assert!(info.partitions.is_empty());
}

#[test]
fn clones_1to1_handles_dirty_target_and_clean_zero_skip() {
    let src_p = temp_img("clone_src");
    let dst_dirty_p = temp_img("clone_dst_dirty");
    let dst_clean_p = temp_img("clone_dst_clean");
    let size = 12 * 1024 * 1024u64;

    // 來源磁碟：前 4MiB 有特徵資料，中 4MiB 全零，後 4MiB 有另一組特徵資料
    let src = FileBlockDevice::create_sized(&src_p, size, 512).unwrap();
    let mut pat1 = vec![0x3Cu8; 4 * 1024 * 1024];
    pat1[0] = 0x53; // 'S'
    pat1[1] = 0x58; // 'X'
    pat1[2] = 0x50; // 'P'
    pat1[3] = 0x43; // 'C'
    src.write_at(0, &pat1).unwrap();
    let pat3: Vec<u8> = (0..(4 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
    src.write_at(8 * 1024 * 1024, &pat3).unwrap();
    src.flush().unwrap();

    // 測試 1：目標碟預先填滿 0xAA（舊資料），安全預設 target_is_clean_zeroed=false 必須把中間 4MiB 清零！
    let dst_dirty = FileBlockDevice::create_sized(&dst_dirty_p, size, 512).unwrap();
    dst_dirty
        .write_at(4 * 1024 * 1024, &vec![0xAAu8; 4 * 1024 * 1024])
        .unwrap();
    let opts_safe = CloneOptions {
        chunk_size: 2 * 1024 * 1024,
        queue_depth: 3,
        target_is_clean_zeroed: false,
        bad_sector_policy: BadSectorPolicy::Abort,
        verify_after_clone: true,
    };
    let rep_safe = clone_1to1(
        Arc::new(FileBlockDevice::open_readonly(&src_p, 512).unwrap()),
        Arc::new(dst_dirty),
        &opts_safe,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();

    assert!(rep_safe.verified_ok);
    assert_eq!(rep_safe.zero_bytes_detected, 4 * 1024 * 1024);
    assert_eq!(rep_safe.zero_bytes_skipped, 0);
    assert_eq!(rep_safe.bytes_written, size);
    assert_eq!(
        std::fs::read(&src_p).unwrap(),
        std::fs::read(&dst_dirty_p).unwrap()
    );

    // 測試 2：全新全零目標碟 + target_is_clean_zeroed=true 必須略過全零寫入並保持位元組一致！
    let dst_clean = FileBlockDevice::create_sized(&dst_clean_p, size, 512).unwrap();
    let opts_fast = CloneOptions {
        chunk_size: 2 * 1024 * 1024,
        queue_depth: 3,
        target_is_clean_zeroed: true,
        bad_sector_policy: BadSectorPolicy::Abort,
        verify_after_clone: true,
    };
    let rep_fast = clone_1to1(
        Arc::new(FileBlockDevice::open_readonly(&src_p, 512).unwrap()),
        Arc::new(dst_clean),
        &opts_fast,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();

    assert!(rep_fast.verified_ok);
    assert_eq!(rep_fast.zero_bytes_skipped, 4 * 1024 * 1024);
    assert_eq!(rep_fast.bytes_written, 8 * 1024 * 1024);
    assert_eq!(rep_fast.source_xxh3, rep_safe.source_xxh3);
    assert_eq!(
        std::fs::read(&src_p).unwrap(),
        std::fs::read(&dst_clean_p).unwrap()
    );

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_dirty_p);
    let _ = std::fs::remove_file(&dst_clean_p);
}

#[test]
fn bad_sector_skip_and_zero_recovers_surrounding_data() {
    let src_p = temp_img("bad_src");
    let dst_p = temp_img("bad_dst");
    let size = 1024 * 1024u64; // 1 MiB = 2048 sectors

    let src = FileBlockDevice::create_sized(&src_p, size, 512).unwrap();
    let data = vec![0x5Au8; size as usize];
    src.write_at(0, &data).unwrap();
    src.flush().unwrap();

    let bad_lbas = vec![10u64, 512u64, 2047u64];
    let src_faulty = FileBlockDevice::open_readonly(&src_p, 512)
        .unwrap()
        .with_bad_lbas(bad_lbas.clone());
    let dst = FileBlockDevice::create_sized(&dst_p, size, 512).unwrap();

    let opts = CloneOptions {
        chunk_size: 256 * 1024,
        queue_depth: 2,
        target_is_clean_zeroed: false,
        bad_sector_policy: BadSectorPolicy::SkipAndZero { max_retries: 2 },
        verify_after_clone: true,
    };
    let report = clone_1to1(
        Arc::new(src_faulty),
        Arc::new(dst),
        &opts,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .unwrap();

    assert!(report.verified_ok);
    assert_eq!(report.bad_sectors, bad_lbas);

    let out = std::fs::read(&dst_p).unwrap();
    for lba in 0..2048u64 {
        let s = (lba * 512) as usize;
        let expected = if bad_lbas.contains(&lba) { 0x00 } else { 0x5A };
        assert!(
            out[s..s + 512].iter().all(|&b| b == expected),
            "LBA {} 不符",
            lba
        );
    }

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_p);
}

fn mock_disk(path: &str, size: u64, is_system: bool, is_ro: bool) -> DiskInfo {
    DiskInfo {
        index: 0,
        device_path: path.to_string(),
        model: "測試硬碟".to_string(),
        serial: "SN123".to_string(),
        bus_type: BusType::Sata,
        size_bytes: size,
        logical_sector_size: 512,
        physical_sector_size: 4096,
        is_removable: false,
        is_system_disk: is_system,
        is_readonly: is_ro,
        smart_health: SmartHealthStatus::Healthy,
        partition_table: fast_hdd_clone_core::partition::PartitionTableInfo {
            style: PartitionStyle::Uninitialized,
            disk_signature_or_guid: String::new(),
            partitions: Vec::new(),
            warnings: Vec::new(),
            unallocated_regions: Vec::new(),
        },
    }
}

#[test]
fn safety_guards_block_dangerous_operations() {
    let s = mock_disk(r"\\.\PhysicalDrive0", 500_000, true, false);
    let d_same = mock_disk(r"\\.\PhysicalDrive0", 500_000, true, false);
    assert!(matches!(
        validate_clone_safety(&s, &d_same, false, false),
        Err(CloneError::SafetyBlocked(_))
    ));

    let src_other = mock_disk(r"\\.\PhysicalDrive1", 500_000, false, false);
    let dst_sys = mock_disk(r"\\.\PhysicalDrive0", 500_000, true, false);
    // 桌面模式硬鎖禁止覆寫系統碟
    assert!(matches!(
        validate_clone_safety(&src_other, &dst_sys, false, false),
        Err(CloneError::SafetyBlocked(_))
    ));
    // WinPE 離線模式允許覆寫（並附加警示）
    let ok_pe = validate_clone_safety(&src_other, &dst_sys, true, false).unwrap();
    assert!(!ok_pe.warnings.is_empty());

    // 唯讀目標碟攔截
    let dst_ro = mock_disk(r"\\.\PhysicalDrive2", 500_000, false, true);
    assert!(matches!(
        validate_clone_safety(&src_other, &dst_ro, false, false),
        Err(CloneError::SafetyBlocked(_))
    ));

    // M1 1:1 目標小於來源攔截
    let dst_small = mock_disk(r"\\.\PhysicalDrive2", 250_000, false, false);
    assert!(matches!(
        validate_clone_safety(&src_other, &dst_small, false, false),
        Err(CloneError::SafetyBlocked(_))
    ));
}
