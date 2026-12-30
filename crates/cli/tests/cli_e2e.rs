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
