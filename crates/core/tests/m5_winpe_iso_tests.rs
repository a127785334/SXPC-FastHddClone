//! M5 純 Rust WinPE ISO 9660 + Joliet + El Torito 雙開機、`efisys.bin` FAT16 映像與輔助函式測試。

use fast_hdd_clone_core::winpe::iso_builder::{
    build_bootable_iso, build_efisys_fat16_image, IsoBuildOptions, ISO_SECTOR_SIZE,
};
use fast_hdd_clone_core::winpe::{
    generate_desktop_launcher_cmd, generate_fresh_winpeshl_ini, generate_sxpc_boot_cmd,
    merge_existing_winpeshl_ini, parse_reagentc_winre_dir, resolve_existing_wim_path,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sxpc_winpe_test_{}_{}", tag, ts));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn verify_fat16_efisys(img: &[u8], expected_payload: &[u8]) {
    assert_eq!(&img[0..3], &[0xEB, 0x3C, 0x90]);
    assert_eq!(&img[54..62], b"FAT16   ");
    assert_eq!(&img[510..512], &[0x55, 0xAA]);

    let bps = u16::from_le_bytes([img[11], img[12]]) as usize;
    let spc = img[13] as usize;
    let reserved = u16::from_le_bytes([img[14], img[15]]) as usize;
    let num_fats = img[16] as usize;
    let root_entries = u16::from_le_bytes([img[17], img[18]]) as usize;
    let tot_sec16 = u16::from_le_bytes([img[19], img[20]]) as usize;
    let tot_sec32 = u32::from_le_bytes(img[32..36].try_into().unwrap()) as usize;
    let total_sectors = if tot_sec16 != 0 { tot_sec16 } else { tot_sec32 };
    let fat_sectors = u16::from_le_bytes([img[22], img[23]]) as usize;

    assert_eq!(bps, 512);
    assert_eq!(num_fats, 2);
    assert_eq!(total_sectors * bps, img.len());
    assert!(
        total_sectors <= 0xFFFF,
        "應小於 65536 磁區避免舊 UEFI 相容問題"
    );

    let root_sectors = (root_entries * 32) / bps;
    let data_sectors = total_sectors - reserved - num_fats * fat_sectors - root_sectors;
    let clusters = data_sectors / spc;
    assert!(
        (4085..=65524).contains(&clusters),
        "FAT16 cluster 數超出規範: {}",
        clusters
    );

    let fat1_off = reserved * bps;
    let fat2_off = fat1_off + fat_sectors * bps;
    assert_eq!(
        &img[fat1_off..fat1_off + fat_sectors * bps],
        &img[fat2_off..fat2_off + fat_sectors * bps],
        "FAT1 與 FAT2 必須完全鏡像一致"
    );

    let root_off = fat2_off + fat_sectors * bps;
    let data_off = root_off + root_sectors * bps;
    let cluster_bytes = spc * bps;
    let read_fat = |c: usize| -> u16 {
        let p = fat1_off + c * 2;
        u16::from_le_bytes([img[p], img[p + 1]])
    };
    let cluster_slice = |c: usize| -> &[u8] {
        let p = data_off + (c - 2) * cluster_bytes;
        &img[p..p + cluster_bytes]
    };

    // Root -> EFI
    assert_eq!(&img[root_off..root_off + 11], b"EFI        ");
    let efi_c = u16::from_le_bytes([img[root_off + 26], img[root_off + 27]]) as usize;
    let efi_dir = cluster_slice(efi_c);
    assert_eq!(&efi_dir[64..75], b"BOOT       ");
    let boot_c = u16::from_le_bytes([efi_dir[90], efi_dir[91]]) as usize;

    // \EFI\BOOT -> BOOTX64.EFI
    let boot_dir = cluster_slice(boot_c);
    assert_eq!(&boot_dir[64..75], b"BOOTX64 EFI");
    let mut cur_c = u16::from_le_bytes([boot_dir[90], boot_dir[91]]) as usize;
    let file_size = u32::from_le_bytes(boot_dir[92..96].try_into().unwrap()) as usize;
    assert_eq!(file_size, expected_payload.len());

    let mut extracted = Vec::with_capacity(file_size);
    while extracted.len() < file_size {
        let take = (file_size - extracted.len()).min(cluster_bytes);
        extracted.extend_from_slice(&cluster_slice(cur_c)[..take]);
        let next = read_fat(cur_c);
        if next >= 0xFFF8 {
            break;
        }
        cur_c = next as usize;
    }
    assert_eq!(extracted, expected_payload);
}

#[test]
fn efisys_fat16_image_is_valid_fat16_with_bootx64_efi() {
    for sz in [1_600 * 1024usize, 4_200 * 1024usize] {
        let payload: Vec<u8> = (0..sz)
            .map(|i| ((i.wrapping_mul(37)) ^ (i >> 9)) as u8)
            .collect();
        let img = build_efisys_fat16_image(&payload).expect("build_efisys_fat16_image 應成功");
        verify_fat16_efisys(&img, &payload);
    }
}

fn read_joliet_tree(
    iso: &[u8],
    lba: u32,
    len: u32,
    prefix: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
) {
    let base = lba as usize * ISO_SECTOR_SIZE;
    let mut pos = 0usize;
    while pos < len as usize {
        let rlen = iso[base + pos] as usize;
        if rlen == 0 {
            let next_sector = ((pos / ISO_SECTOR_SIZE) + 1) * ISO_SECTOR_SIZE;
            pos = next_sector;
            continue;
        }
        let rec = &iso[base + pos..base + pos + rlen];
        let ext_lba = u32::from_le_bytes(rec[2..6].try_into().unwrap());
        let data_len = u32::from_le_bytes(rec[10..14].try_into().unwrap());
        let flags = rec[25];
        let id_len = rec[32] as usize;
        let id_bytes = &rec[33..33 + id_len];

        if !(id_len == 1 && (id_bytes[0] == 0x00 || id_bytes[0] == 0x01)) {
            let u16s: Vec<u16> = id_bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            let raw_name = String::from_utf16(&u16s).expect("Joliet 名稱應為合法 UTF-16BE");
            let name = raw_name.strip_suffix(";1").unwrap_or(&raw_name);
            let full = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{}/{}", prefix, name)
            };
            if (flags & 0x02) != 0 {
                read_joliet_tree(iso, ext_lba, data_len, &full, out);
            } else {
                let fstart = ext_lba as usize * ISO_SECTOR_SIZE;
                out.insert(full, iso[fstart..fstart + data_len as usize].to_vec());
            }
        }
        pos += rlen;
    }
}

fn verify_catalog_checksum(entry: &[u8]) {
    assert_eq!(entry[0], 0x01);
    assert_eq!(&entry[30..32], &[0x55, 0xAA]);
    let mut sum = 0u16;
    for c in entry[0..32].as_chunks::<2>().0 {
        sum = sum.wrapping_add(u16::from_le_bytes(*c));
    }
    assert_eq!(sum, 0, "El Torito Validation Entry 16-bit 總和必須為 0");
}

#[test]
fn iso9660_joliet_el_torito_dual_boot_structure_and_payloads() {
    let dir = temp_dir("iso_dual");
    let stage = dir.join("stage");
    fs::create_dir_all(stage.join("Boot")).unwrap();
    fs::create_dir_all(stage.join("EFI/Microsoft/Boot")).unwrap();
    fs::create_dir_all(stage.join("sources")).unwrap();

    let bios_bin = vec![0xB1u8; 4096];
    let efi_bin = build_efisys_fat16_image(&vec![0xEFu8; 16 * 1024]).unwrap();
    let bcd_data = b"REGF_MOCK_BCD_DATA".to_vec();
    let zh_note = "SXPC 三鈊電腦 繁體中文救援碟測試 許功蓋\n"
        .as_bytes()
        .to_vec();
    let wim_mock: Vec<u8> = (0..10_000).map(|i| (i * 13 % 251) as u8).collect();

    fs::write(stage.join("Boot/etfsboot.com"), &bios_bin).unwrap();
    fs::write(stage.join("EFI/Microsoft/Boot/efisys.bin"), &efi_bin).unwrap();
    fs::write(stage.join("EFI/Microsoft/Boot/BCD"), &bcd_data).unwrap();
    fs::write(stage.join("三鈊電腦說明.txt"), &zh_note).unwrap();
    fs::write(stage.join("sources/boot.wim"), &wim_mock).unwrap();

    // 1. Dual-boot ISO (BIOS + UEFI)
    let iso_dual = dir.join("sxpc_dual.iso");
    let rep = build_bootable_iso(
        &stage,
        &iso_dual,
        &IsoBuildOptions {
            volume_id: "SXPC_WINPE".to_string(),
            bios_boot_rel: Some("Boot/etfsboot.com".to_string()),
            uefi_boot_rel: Some("EFI/Microsoft/Boot/efisys.bin".to_string()),
        },
        |_, _| {},
    )
    .unwrap();
    assert!(rep.has_bios_boot && rep.has_uefi_boot);

    let iso = fs::read(&iso_dual).unwrap();
    assert_eq!(iso.len() as u64, rep.total_bytes);
    assert_eq!(iso[16 * ISO_SECTOR_SIZE], 1); // PVD
    assert_eq!(
        &iso[16 * ISO_SECTOR_SIZE + 1..16 * ISO_SECTOR_SIZE + 6],
        b"CD001"
    );
    assert_eq!(iso[17 * ISO_SECTOR_SIZE], 0); // El Torito Boot Record
    assert_eq!(
        &iso[17 * ISO_SECTOR_SIZE + 7..17 * ISO_SECTOR_SIZE + 30],
        b"EL TORITO SPECIFICATION"
    );
    let cat_lba = u32::from_le_bytes(
        iso[17 * ISO_SECTOR_SIZE + 71..17 * ISO_SECTOR_SIZE + 75]
            .try_into()
            .unwrap(),
    );
    let svd_off = 18 * ISO_SECTOR_SIZE;
    assert_eq!(iso[svd_off], 2); // Joliet SVD
    assert_eq!(&iso[svd_off + 88..svd_off + 91], &[0x25, 0x2F, 0x45]);
    assert_eq!(iso[19 * ISO_SECTOR_SIZE], 255); // Terminator

    let cat = &iso[cat_lba as usize * ISO_SECTOR_SIZE..(cat_lba as usize + 1) * ISO_SECTOR_SIZE];
    verify_catalog_checksum(&cat[0..32]);
    assert_eq!(cat[1], 0x00); // BIOS platform
    assert_eq!(cat[32], 0x88); // BIOS bootable
    assert_eq!(cat[64], 0x91); // Final section header
    assert_eq!(cat[65], 0xEF); // UEFI platform
    assert_eq!(cat[96], 0x88); // UEFI bootable

    let j_root_lba = u32::from_le_bytes(iso[svd_off + 158..svd_off + 162].try_into().unwrap());
    let j_root_len = u32::from_le_bytes(iso[svd_off + 166..svd_off + 170].try_into().unwrap());
    let mut tree = BTreeMap::new();
    read_joliet_tree(&iso, j_root_lba, j_root_len, "", &mut tree);

    assert_eq!(tree.get("Boot/etfsboot.com"), Some(&bios_bin));
    assert_eq!(tree.get("EFI/Microsoft/Boot/efisys.bin"), Some(&efi_bin));
    assert_eq!(tree.get("EFI/Microsoft/Boot/BCD"), Some(&bcd_data));
    assert_eq!(tree.get("三鈊電腦說明.txt"), Some(&zh_note));
    assert_eq!(tree.get("sources/boot.wim"), Some(&wim_mock));

    // 2. UEFI-only fallback ISO
    let iso_uefi = dir.join("sxpc_uefi.iso");
    let rep2 = build_bootable_iso(
        &stage,
        &iso_uefi,
        &IsoBuildOptions {
            volume_id: "SXPC_UEFI".to_string(),
            bios_boot_rel: None,
            uefi_boot_rel: Some("EFI/Microsoft/Boot/efisys.bin".to_string()),
        },
        |_, _| {},
    )
    .unwrap();
    assert!(!rep2.has_bios_boot && rep2.has_uefi_boot);
    let iso2 = fs::read(&iso_uefi).unwrap();
    let cat2_lba = u32::from_le_bytes(
        iso2[17 * ISO_SECTOR_SIZE + 71..17 * ISO_SECTOR_SIZE + 75]
            .try_into()
            .unwrap(),
    );
    let cat2 = &iso2[cat2_lba as usize * ISO_SECTOR_SIZE..];
    verify_catalog_checksum(&cat2[0..32]);
    assert_eq!(cat2[1], 0xEF);
    assert_eq!(cat2[32], 0x88);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn winpeshl_and_wim_resolution_helpers() {
    let fresh = generate_fresh_winpeshl_ini(true, true);
    assert!(
        fresh.contains("wpeinit.exe") && fresh.contains("sxpc_boot.cmd") && fresh.contains("/k ")
    );
    let fresh_no_keep = generate_fresh_winpeshl_ini(true, false);
    assert!(fresh_no_keep.contains("/c "));
    let boot_cmd = generate_sxpc_boot_cmd(true);
    assert!(boot_cmd.contains("SXPC(三鈊電腦)") && boot_cmd.contains("SXPC-FastHddClone.exe"));
    assert!(generate_desktop_launcher_cmd().contains("SXPC-FastHddClone.exe"));

    // 非破壞性合併微PE winpeshl.ini + 冪等性
    let wepe = "[LaunchApps]\r\n%SYSTEMDRIVE%\\Windows\\System32\\PECMD.EXE, MAIN PECMD.INI\r\n";
    assert!(merge_existing_winpeshl_ini(Some(wepe), false).is_none());
    let merged = merge_existing_winpeshl_ini(Some(wepe), true).expect("應產生合併結果");
    assert!(merged.contains("PECMD.EXE"));
    assert!(merged.contains("SXPC-FastHddClone.exe"));
    assert!(
        merge_existing_winpeshl_ini(Some(&merged), true).is_none(),
        "重複合併應保持冪等"
    );

    // 語系無關 reagentc 解析
    let zhtw = "Windows RE 位置:           \\\\?\\GLOBALROOT\\device\\harddisk0\\partition4\\Recovery\\WindowsRE\r\n";
    let enus = "    Windows RE location:       \\\\?\\GLOBALROOT\\device\\harddisk0\\partition3\\Recovery\\WindowsRE\n";
    assert_eq!(
        parse_reagentc_winre_dir(zhtw).as_deref(),
        Some(r"\\?\GLOBALROOT\device\harddisk0\partition4\Recovery\WindowsRE")
    );
    assert_eq!(
        parse_reagentc_winre_dir(enus).as_deref(),
        Some(r"\\?\GLOBALROOT\device\harddisk0\partition3\Recovery\WindowsRE")
    );

    // WIM 探測與 .esd 攔截
    let dir = temp_dir("wim_resolve");
    fs::create_dir_all(dir.join("wepe")).unwrap();
    let wepe_wim = dir.join("wepe").join("wepe64.wim");
    fs::write(&wepe_wim, b"MSWIM").unwrap();
    assert_eq!(resolve_existing_wim_path(&dir).unwrap(), wepe_wim);

    fs::create_dir_all(dir.join("sources")).unwrap();
    let std_wim = dir.join("sources").join("boot.wim");
    fs::write(&std_wim, b"MSWIM").unwrap();
    assert_eq!(resolve_existing_wim_path(&dir).unwrap(), std_wim);

    let esd = dir.join("install.esd");
    fs::write(&esd, b"ESD").unwrap();
    assert!(resolve_existing_wim_path(&esd).is_err());

    let _ = fs::remove_dir_all(&dir);
}
