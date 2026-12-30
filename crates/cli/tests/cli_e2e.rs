//! `sxpc-clone-cli` 端對端命令列測試（UTF-8 繁中輸出、GPT 檢視、1:1 對烤與校驗、SIMD 基準測試）。

use fast_hdd_clone_core::disk::file_device::FileBlockDevice;
use fast_hdd_clone_core::disk::BlockDevice;
use std::path::PathBuf;
use std::process::Command;

fn cli_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sxpc-clone-cli"))
}

fn temp_img(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sxpc_cli_e2e_{}_{}_{}.img",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        name
    ));
    p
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

fn create_sample_gpt_img(path: &PathBuf, size_bytes: u64) {
    let dev = FileBlockDevice::create_sized(path, size_bytes, 512).unwrap();
    let total_lbas = size_bytes / 512;

    let mut pmbr = [0u8; 512];
    pmbr[446 + 4] = 0xEE;
    pmbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    pmbr[446 + 12..446 + 16].copy_from_slice(&((total_lbas - 1) as u32).to_le_bytes());
    pmbr[510] = 0x55;
    pmbr[511] = 0xAA;
    dev.write_at(0, &pmbr).unwrap();

    let mut entries = vec![0u8; 128 * 128];
    entries[0..16].copy_from_slice(&parse_guid_le("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"));
    entries[16..32].copy_from_slice(&[1u8; 16]);
    entries[32..40].copy_from_slice(&2048u64.to_le_bytes());
    entries[40..48].copy_from_slice(&(total_lbas - 64).to_le_bytes());
    for (i, cu) in "三鈊資料碟".encode_utf16().enumerate() {
        let p = 56 + i * 2;
        entries[p..p + 2].copy_from_slice(&cu.to_le_bytes());
    }
    let arr_crc = crc32fast::hash(&entries);

    let mut hdr = [0u8; 512];
    hdr[0..8].copy_from_slice(b"EFI PART");
    hdr[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
    hdr[24..32].copy_from_slice(&1u64.to_le_bytes());
    hdr[32..40].copy_from_slice(&(total_lbas - 1).to_le_bytes());
    hdr[40..48].copy_from_slice(&34u64.to_le_bytes());
    hdr[48..56].copy_from_slice(&(total_lbas - 34).to_le_bytes());
    hdr[56..72].copy_from_slice(&parse_guid_le("aaaabbbb-cccc-dddd-eeee-001122334455"));
    hdr[72..80].copy_from_slice(&2u64.to_le_bytes());
    hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
    hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
    hdr[88..92].copy_from_slice(&arr_crc.to_le_bytes());
    let h_crc = crc32fast::hash(&hdr[..92]);
    hdr[16..20].copy_from_slice(&h_crc.to_le_bytes());

    dev.write_at(512, &hdr).unwrap();
    dev.write_at(1024, &entries).unwrap();
    dev.flush().unwrap();
}

#[test]
fn cli_version_inspect_clone_and_bench_work_end_to_end() {
    // 1. version
    let v_out = Command::new(cli_bin()).arg("version").output().unwrap();
    assert!(v_out.status.success(), "version 失敗: {:?}", v_out);
    let v_txt = String::from_utf8(v_out.stdout).unwrap();
    assert!(v_txt.contains("SXPC"));
    assert!(v_txt.contains("三鈊電腦"));
    assert!(v_txt.contains("通過"));

    // 2. inspect 含繁體中文「三鈊」GPT 名稱
    let src_p = temp_img("cli_src");
    let dst_p = temp_img("cli_dst");
    create_sample_gpt_img(&src_p, 8 * 1024 * 1024);

    let i_out = Command::new(cli_bin())
        .args(["inspect", src_p.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(i_out.status.success(), "inspect 失敗: {:?}", i_out);
    let i_txt = String::from_utf8(i_out.stdout).unwrap();
    assert!(i_txt.contains("GPT"));
    assert!(i_txt.contains("三鈊資料碟"));
    assert!(i_txt.contains("4K 已對齊"));

    // 3. clone --verify --yes
    let c_out = Command::new(cli_bin())
        .args([
            "clone",
            "--source",
            src_p.to_str().unwrap(),
            "--target",
            dst_p.to_str().unwrap(),
            "--chunk-mb",
            "2",
            "--verify",
            "--yes",
        ])
        .output()
        .unwrap();
    assert!(
        c_out.status.success(),
        "clone 失敗: stderr={}",
        String::from_utf8_lossy(&c_out.stderr)
    );
    let c_txt = String::from_utf8(c_out.stdout).unwrap();
    assert!(c_txt.contains("驗證一致"));
    assert_eq!(
        std::fs::read(&src_p).unwrap(),
        std::fs::read(&dst_p).unwrap()
    );

    // 4. bench-zero
    let b_out = Command::new(cli_bin())
        .args(["bench-zero", "--size-mb", "16"])
        .output()
        .unwrap();
    assert!(b_out.status.success(), "bench-zero 失敗: {:?}", b_out);
    let b_txt = String::from_utf8(b_out.stdout).unwrap();
    assert!(b_txt.contains("全零 (正確)"));

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_p);
}

#[test]
fn cli_m2_init_fat32_convert_and_restore() {
    let img_p = temp_img("m2_cli");
    let bak_p =
        std::env::temp_dir().join(format!("sxpc_cli_m2_bak_{}.sxpcbak", std::process::id()));
    let _ = FileBlockDevice::create_sized(&img_p, 80 * 1024 * 1024, 512).unwrap();

    let run = |args: &[&str]| {
        let out = Command::new(cli_bin()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "CLI 指令失敗 {:?}\nstderr={}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let s = img_p.to_str().unwrap();
    let b = bak_p.to_str().unwrap();

    let init_out = run(&["init", "--target", s, "--style", "gpt", "--yes"]);
    assert!(init_out.contains("GPT"));

    let cp_out = run(&[
        "create-part",
        "--target",
        s,
        "--kind",
        "fat32",
        "--label",
        "SXPC_DATA",
        "--format-fat32",
        "--yes",
    ]);
    assert!(cp_out.contains("4K 已對齊"));
    assert!(cp_out.contains("FAT32 格式化"));

    let conv_out = run(&[
        "convert", "--target", s, "--to", "mbr", "--backup", b, "--yes",
    ]);
    assert!(conv_out.contains("MBR"));

    let insp_mbr = run(&["inspect", s]);
    assert!(insp_mbr.contains("FAT32"));

    let rest_out = run(&["restore-pt", "--target", s, "--backup", b, "--yes"]);
    assert!(rest_out.contains("GPT"));

    let _ = std::fs::remove_file(&img_p);
    let _ = std::fs::remove_file(&bak_p);
}

#[test]
fn cli_m3_analyze_usage_and_smart_clone() {
    use fast_hdd_clone_core::partition::writer::{
        generate_uuid_v4_bytes, write_gpt_table, GptEntrySpec, GUID_BASIC_DATA, GUID_EFI_SYSTEM,
        GUID_WINRE,
    };

    let src_p = temp_img("m3_cli_src");
    let dst_big_p = temp_img("m3_cli_big");
    let dst_small_p = temp_img("m3_cli_small");

    let mib = |n: u64| n * 1024 * 1024;
    let src = FileBlockDevice::create_sized(&src_p, mib(80), 512).unwrap();
    write_gpt_table(
        &src,
        generate_uuid_v4_bytes(0xC110),
        &[
            GptEntrySpec {
                type_guid: GUID_EFI_SYSTEM.to_string(),
                unique_guid: generate_uuid_v4_bytes(1),
                first_lba: mib(1) / 512,
                last_lba: mib(5) / 512 - 1,
                attributes: 0,
                name: "EFI".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_BASIC_DATA.to_string(),
                unique_guid: generate_uuid_v4_bytes(2),
                first_lba: mib(5) / 512,
                last_lba: mib(69) / 512 - 1,
                attributes: 0,
                name: "三鈊主區".to_string(),
            },
            GptEntrySpec {
                type_guid: GUID_WINRE.to_string(),
                unique_guid: generate_uuid_v4_bytes(3),
                first_lba: mib(69) / 512,
                last_lba: mib(77) / 512 - 1,
                attributes: 0,
                name: "WinRE".to_string(),
            },
        ],
    )
    .unwrap();

    // 寫入 64 MiB 合成 NTFS（前 8 MiB 使用）
    let part_start = mib(5);
    let part_size = mib(64);
    let bps = 512u64;
    let spc = 8u64;
    let cluster_size = bps * spc;
    let total_sectors = (part_size / bps) - 1;
    let total_clusters = (total_sectors * bps) / cluster_size;
    let mut boot = [0u8; 512];
    boot[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[11..13].copy_from_slice(&(bps as u16).to_le_bytes());
    boot[13] = spc as u8;
    boot[40..48].copy_from_slice(&total_sectors.to_le_bytes());
    boot[48..56].copy_from_slice(&2u64.to_le_bytes());
    boot[64] = (-10i8) as u8;
    boot[510] = 0x55;
    boot[511] = 0xAA;
    src.write_at(part_start, &boot).unwrap();
    src.write_at(part_start + part_size - bps, &boot).unwrap();

    let bm_len = (total_clusters as usize).div_ceil(8);
    let mut bitmap = vec![0u8; bm_len];
    for c in 0..(8 * 256) {
        bitmap[c / 8] |= 1 << (c % 8);
    }
    let mut bm_padded = vec![0u8; cluster_size as usize];
    bm_padded[..bitmap.len()].copy_from_slice(&bitmap);
    src.write_at(part_start + 10 * cluster_size, &bm_padded)
        .unwrap();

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
    rec[122] = 10;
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
    src.write_at(part_start + 2 * cluster_size + 6 * 1024, &rec)
        .unwrap();
    src.flush().unwrap();
    drop(src);

    let run = |args: &[&str]| {
        let out = Command::new(cli_bin()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "CLI 指令失敗 {:?}\nstderr={}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let s = src_p.to_str().unwrap();
    let usage_out = run(&["analyze-usage", s]);
    assert!(usage_out.contains("NTFS"));
    assert!(usage_out.contains("三鈊主區"));

    let s2l_out = run(&[
        "smart-clone",
        "--source",
        s,
        "--target",
        dst_big_p.to_str().unwrap(),
        "--mode",
        "small-to-large",
        "--target-size-mb",
        "128",
        "--yes",
    ]);
    assert!(s2l_out.contains("智慧克隆完成"));
    assert!(s2l_out.contains("跳過空白"));

    let l2s_out = run(&[
        "smart-clone",
        "--source",
        s,
        "--target",
        dst_small_p.to_str().unwrap(),
        "--mode",
        "large-to-small",
        "--target-size-mb",
        "48",
        "--yes",
    ]);
    assert!(l2s_out.contains("智慧克隆完成"));
    assert_eq!(std::fs::metadata(&dst_small_p).unwrap().len(), mib(48));

    let _ = std::fs::remove_file(&src_p);
    let _ = std::fs::remove_file(&dst_big_p);
    let _ = std::fs::remove_file(&dst_small_p);
}

#[test]
fn cli_m4_align_4k_end_to_end() {
    let img_p = temp_img("m4_cli_lba63");
    let jrn_p = std::env::temp_dir().join(format!(
        "sxpc_cli_m4_jrn_{}.journal.json",
        std::process::id()
    ));
    let dev = FileBlockDevice::create_sized(&img_p, 16 * 1024 * 1024, 512).unwrap();
    let old_lba = 63u32;
    let sec_cnt = (8 * 1024 * 1024 / 512) as u32;
    let mut mbr = [0u8; 512];
    mbr[440..444].copy_from_slice(&0xAABB_CCDDu32.to_le_bytes());
    mbr[446] = 0x80;
    mbr[446 + 4] = 0x07;
    mbr[446 + 8..446 + 12].copy_from_slice(&old_lba.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&sec_cnt.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    dev.write_at(0, &mbr).unwrap();
    dev.flush().unwrap();
    drop(dev);

    let s = img_p.to_str().unwrap();
    let j = jrn_p.to_str().unwrap();

    let dry_out = Command::new(cli_bin())
        .args(["align-4k", "--target", s, "--dry-run"])
        .output()
        .unwrap();
    assert!(
        dry_out.status.success(),
        "align-4k dry-run 失敗: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    assert!(String::from_utf8(dry_out.stdout).unwrap().contains("是 ✓"));

    let run_out = Command::new(cli_bin())
        .args(["align-4k", "--target", s, "--journal", j, "--yes"])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "align-4k 執行失敗: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let insp = Command::new(cli_bin())
        .args(["inspect", s])
        .output()
        .unwrap();
    assert!(insp.status.success());
    assert!(String::from_utf8(insp.stdout)
        .unwrap()
        .contains("4K 已對齊"));

    let _ = std::fs::remove_file(&img_p);
    let _ = std::fs::remove_file(&jrn_p);
}
