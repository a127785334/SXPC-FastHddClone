//! 純 Rust 跨平台可開機 ISO 9660 + Joliet (UCS-2 繁體中文長檔名) + El Torito
//! (UEFI + Legacy BIOS 雙開機) 與 FAT16 `efisys.bin` ESP 映像產生器。
//!
//! 全程以串流緩衝寫入磁碟（記憶體佔用低於 16 MiB），無任何外部 `oscdimg.exe` / ADK 依賴。

use crate::error::CloneError;
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

pub const ISO_SECTOR_SIZE: usize = 2048;
const FAT_SECTOR_SIZE: usize = 512;
const IO_CHUNK_BYTES: usize = 1024 * 1024;
const TRAILING_ZERO_SECTORS: usize = 150;

/// 可開機 ISO 打包參數。
#[derive(Debug, Clone)]
pub struct IsoBuildOptions {
    pub volume_id: String,
    /// 相對於 `staging_root` 之 Legacy BIOS 開機映像（如 `"Boot/etfsboot.com"`）。
    pub bios_boot_rel: Option<String>,
    /// 相對於 `staging_root` 之 UEFI 開機映像（如 `"EFI/Microsoft/Boot/efisys.bin"`）。
    pub uefi_boot_rel: Option<String>,
}

/// ISO 打包完成報表。
#[derive(Debug, Clone)]
pub struct IsoBuildReport {
    pub output_path: PathBuf,
    pub total_bytes: u64,
    pub total_sectors: u32,
    pub file_count: usize,
    pub has_bios_boot: bool,
    pub has_uefi_boot: bool,
}

/// 建立符合 El Torito UEFI 規範之 FAT16 superfloppy `efisys.bin` 映像（內含 `\EFI\BOOT\BOOTX64.EFI`）。
pub fn build_efisys_fat16_image(bootx64_efi: &[u8]) -> Result<Vec<u8>, CloneError> {
    if bootx64_efi.is_empty() {
        return Err(CloneError::InvalidParameter(
            "BOOTX64.EFI 內容為空，無法建立 efisys.bin。".to_string(),
        ));
    }

    const RESERVED: usize = 1;
    const NUM_FATS: usize = 2;
    const ROOT_ENTRIES: usize = 512;
    const ROOT_SECTORS: usize = (ROOT_ENTRIES * 32) / FAT_SECTOR_SIZE; // 32

    // 控制映像總大小於 31 MiB 以下，確保 512B 磁區數 <= 65535（避開部分舊 UEFI 韌體對 0 的相容性問題）
    let candidates: &[(usize, u8)] = &[
        (4 * 1024 * 1024, 1),
        (8 * 1024 * 1024, 1),
        (16 * 1024 * 1024, 1),
        (31 * 1024 * 1024, 1),
    ];

    let mut chosen = None;
    for &(size_bytes, spc) in candidates {
        let total_sectors = size_bytes / FAT_SECTOR_SIZE;
        let mut fat_sectors = 1usize;
        for _ in 0..5 {
            let data_sectors =
                total_sectors.saturating_sub(RESERVED + ROOT_SECTORS + NUM_FATS * fat_sectors);
            let clusters = data_sectors / spc as usize;
            fat_sectors = ((clusters + 2) * 2).div_ceil(FAT_SECTOR_SIZE);
        }
        let data_sectors =
            total_sectors.saturating_sub(RESERVED + ROOT_SECTORS + NUM_FATS * fat_sectors);
        let total_clusters = data_sectors / spc as usize;
        if !(4085..=65524).contains(&total_clusters) {
            continue;
        }
        let cluster_bytes = spc as usize * FAT_SECTOR_SIZE;
        let efi_clusters = bootx64_efi.len().div_ceil(cluster_bytes);
        // cluster 2 = \EFI, cluster 3 = \EFI\BOOT, cluster 4.. = BOOTX64.EFI
        if 2 + efi_clusters <= total_clusters {
            chosen = Some((size_bytes, total_sectors, spc, fat_sectors, efi_clusters));
            break;
        }
    }

    let (size_bytes, total_sectors, spc, fat_sectors, efi_clusters) = chosen.ok_or_else(|| {
        CloneError::InvalidParameter(format!(
            "BOOTX64.EFI 體積過大（{} B），超出 efisys FAT16 映像容量上限。",
            bootx64_efi.len()
        ))
    })?;

    let mut img = vec![0u8; size_bytes];

    // 1. BPB (Boot Parameter Block)
    img[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    img[3..11].copy_from_slice(b"MSDOS5.0");
    img[11..13].copy_from_slice(&(FAT_SECTOR_SIZE as u16).to_le_bytes());
    img[13] = spc;
    img[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    img[16] = NUM_FATS as u8;
    img[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    if total_sectors <= 0xFFFF {
        img[19..21].copy_from_slice(&(total_sectors as u16).to_le_bytes());
    } else {
        img[32..36].copy_from_slice(&(total_sectors as u32).to_le_bytes());
    }
    img[21] = 0xF8;
    img[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
    img[24..26].copy_from_slice(&63u16.to_le_bytes());
    img[26..28].copy_from_slice(&255u16.to_le_bytes());
    img[36] = 0x80;
    img[38] = 0x29;
    img[39..43].copy_from_slice(&0x5358_5043u32.to_le_bytes()); // "CPXS"
    img[43..54].copy_from_slice(b"SXPC_EFISYS");
    img[54..62].copy_from_slice(b"FAT16   ");
    img[510] = 0x55;
    img[511] = 0xAA;

    // 2. FAT1 與 FAT2
    let fat1_off = RESERVED * FAT_SECTOR_SIZE;
    let fat2_off = fat1_off + fat_sectors * FAT_SECTOR_SIZE;
    let write_fat_entry = |buf: &mut [u8], cluster: usize, val: u16| {
        let pos = fat1_off + cluster * 2;
        buf[pos..pos + 2].copy_from_slice(&val.to_le_bytes());
    };
    write_fat_entry(&mut img, 0, 0xFFF8);
    write_fat_entry(&mut img, 1, 0xFFFF);
    write_fat_entry(&mut img, 2, 0xFFFF); // \EFI
    write_fat_entry(&mut img, 3, 0xFFFF); // \EFI\BOOT
    for i in 0..efi_clusters {
        let cur = 4 + i;
        let next = if i + 1 == efi_clusters {
            0xFFFF
        } else {
            (cur + 1) as u16
        };
        write_fat_entry(&mut img, cur, next);
    }
    let fat_byte_len = fat_sectors * FAT_SECTOR_SIZE;
    img.copy_within(fat1_off..fat1_off + fat_byte_len, fat2_off);

    // 3. 目錄區與檔案區
    let root_off = fat2_off + fat_byte_len;
    let data_off = root_off + ROOT_SECTORS * FAT_SECTOR_SIZE;
    let cluster_bytes = spc as usize * FAT_SECTOR_SIZE;
    let cluster_off = |c: usize| data_off + (c - 2) * cluster_bytes;

    // Root -> \EFI (cluster 2)
    write_fat16_dirent(
        &mut img[root_off..root_off + 32],
        b"EFI        ",
        0x10,
        2,
        0,
    );

    // \EFI -> ., .., BOOT (cluster 3)
    let efi_dir_off = cluster_off(2);
    write_fat16_dirent(
        &mut img[efi_dir_off..efi_dir_off + 32],
        b".          ",
        0x10,
        2,
        0,
    );
    write_fat16_dirent(
        &mut img[efi_dir_off + 32..efi_dir_off + 64],
        b"..         ",
        0x10,
        0,
        0,
    );
    write_fat16_dirent(
        &mut img[efi_dir_off + 64..efi_dir_off + 96],
        b"BOOT       ",
        0x10,
        3,
        0,
    );

    // \EFI\BOOT -> ., .., BOOTX64.EFI (cluster 4)
    let boot_dir_off = cluster_off(3);
    write_fat16_dirent(
        &mut img[boot_dir_off..boot_dir_off + 32],
        b".          ",
        0x10,
        3,
        0,
    );
    write_fat16_dirent(
        &mut img[boot_dir_off + 32..boot_dir_off + 64],
        b"..         ",
        0x10,
        2,
        0,
    );
    write_fat16_dirent(
        &mut img[boot_dir_off + 64..boot_dir_off + 96],
        b"BOOTX64 EFI",
        0x20,
        4,
        bootx64_efi.len() as u32,
    );

    // 寫入 BOOTX64.EFI 內容
    let file_off = cluster_off(4);
    img[file_off..file_off + bootx64_efi.len()].copy_from_slice(bootx64_efi);

    Ok(img)
}

fn write_fat16_dirent(slot: &mut [u8], name83: &[u8; 11], attr: u8, cluster: u16, size: u32) {
    slot[0..11].copy_from_slice(name83);
    slot[11] = attr;
    // 固定合法 FAT 時間戳（2026-12-30 12:00:00）
    let time: u16 = 12 << 11;
    let date: u16 = ((2026 - 1980) << 9) | (12 << 5) | 30;
    slot[22..24].copy_from_slice(&time.to_le_bytes());
    slot[24..26].copy_from_slice(&date.to_le_bytes());
    slot[26..28].copy_from_slice(&cluster.to_le_bytes());
    slot[28..32].copy_from_slice(&size.to_le_bytes());
}

struct IsoDirNode {
    id: u16,
    parent_id: u16,
    pvd_name: Vec<u8>,
    joliet_name: Vec<u8>,
    children_dirs: Vec<usize>,
    children_files: Vec<usize>,
    pvd_extent_lba: u32,
    pvd_extent_len: u32,
    joliet_extent_lba: u32,
    joliet_extent_len: u32,
}

struct IsoFileNode {
    disk_path: PathBuf,
    rel_lower: String,
    size: u32,
    pvd_name: Vec<u8>,
    joliet_name: Vec<u8>,
    extent_lba: u32,
}

#[derive(Clone)]
struct DirRecordSpec {
    extent_lba: u32,
    data_len: u32,
    flags: u8,
    id: Vec<u8>,
}

fn dir_record_len(id_len: usize) -> usize {
    33 + id_len + usize::from(id_len.is_multiple_of(2))
}

fn normalize_rel_key(s: &str) -> String {
    s.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn encode_pvd_name(raw: &str, is_dir: bool, used: &mut HashSet<Vec<u8>>) -> Vec<u8> {
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect()
    };

    let (base_raw, ext_raw) = if is_dir {
        (raw, "")
    } else if let Some(dot) = raw.rfind('.') {
        if dot > 0 {
            (&raw[..dot], &raw[dot + 1..])
        } else {
            (raw, "")
        }
    } else {
        (raw, "")
    };

    let mut base = sanitize(base_raw);
    if base.is_empty() {
        base = "ITEM".to_string();
    }
    let mut ext = sanitize(ext_raw);
    if base.len() > 28 {
        base.truncate(28);
    }
    if ext.len() > 8 {
        ext.truncate(8);
    }

    let make_candidate = |b: &str, e: &str| -> Vec<u8> {
        let mut s = if e.is_empty() {
            b.to_string()
        } else {
            format!("{}.{}", b, e)
        };
        if !is_dir {
            s.push_str(";1");
        }
        s.into_bytes()
    };

    let mut cand = make_candidate(&base, &ext);
    if used.insert(cand.clone()) {
        return cand;
    }
    for n in 1..10_000u32 {
        let suffix = format!("_{}", n);
        let max_base = 28usize.saturating_sub(suffix.len());
        let mut b = base.clone();
        if b.len() > max_base {
            b.truncate(max_base);
        }
        b.push_str(&suffix);
        cand = make_candidate(&b, &ext);
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    cand
}

fn encode_joliet_name(raw: &str, is_dir: bool, used: &mut HashSet<Vec<u8>>) -> Vec<u8> {
    let suffix = if is_dir { "" } else { ";1" };
    let max_units = 64 - suffix.len();
    let to_utf16be = |s: &str| -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len() * 2);
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_be_bytes());
        }
        out
    };
    let truncate_units = |s: &str, max_u: usize| -> String {
        let mut units = 0usize;
        let mut res = String::new();
        for ch in s.chars() {
            let need = ch.len_utf16();
            if units + need > max_u {
                break;
            }
            res.push(ch);
            units += need;
        }
        res
    };

    let stem = truncate_units(raw, max_units);
    let cand = to_utf16be(&format!("{}{}", stem, suffix));
    if used.insert(cand.clone()) {
        return cand;
    }
    for n in 1..10_000u32 {
        let tag = format!("_{}", n);
        let base = truncate_units(raw, max_units.saturating_sub(tag.len()));
        let next = to_utf16be(&format!("{}{}{}", base, tag, suffix));
        if used.insert(next.clone()) {
            return next;
        }
    }
    cand
}

fn layout_dir_extent(records: &[DirRecordSpec]) -> (u32, Vec<u8>) {
    let mut out = Vec::with_capacity(ISO_SECTOR_SIZE);
    let mut pos = 0usize;
    for rec in records {
        let rlen = dir_record_len(rec.id.len());
        let rem = ISO_SECTOR_SIZE - (pos % ISO_SECTOR_SIZE);
        if rem < rlen {
            out.resize(out.len() + rem, 0);
            pos += rem;
        }
        let mut entry = vec![0u8; rlen];
        entry[0] = rlen as u8;
        entry[1] = 0; // EA record length
        write_u32_both(&mut entry[2..10], rec.extent_lba);
        write_u32_both(&mut entry[10..18], rec.data_len);
        entry[18..25].copy_from_slice(&[126, 12, 30, 12, 0, 0, 0]);
        entry[25] = rec.flags;
        entry[26] = 0;
        entry[27] = 0;
        write_u16_both(&mut entry[28..32], 1);
        entry[32] = rec.id.len() as u8;
        entry[33..33 + rec.id.len()].copy_from_slice(&rec.id);
        out.extend_from_slice(&entry);
        pos += rlen;
    }
    let tail = out.len() % ISO_SECTOR_SIZE;
    if tail != 0 {
        out.resize(out.len() + (ISO_SECTOR_SIZE - tail), 0);
    }
    if out.is_empty() {
        out.resize(ISO_SECTOR_SIZE, 0);
    }
    let sectors = (out.len() / ISO_SECTOR_SIZE) as u32;
    (sectors, out)
}

fn build_dir_records_for(
    dirs: &[IsoDirNode],
    files: &[IsoFileNode],
    dir_idx: usize,
    joliet: bool,
) -> Vec<DirRecordSpec> {
    let dir = &dirs[dir_idx];
    let parent_idx = dirs
        .iter()
        .position(|d| d.id == dir.parent_id)
        .unwrap_or(dir_idx);
    let parent = &dirs[parent_idx];

    let (self_lba, self_len) = if joliet {
        (dir.joliet_extent_lba, dir.joliet_extent_len)
    } else {
        (dir.pvd_extent_lba, dir.pvd_extent_len)
    };
    let (par_lba, par_len) = if joliet {
        (parent.joliet_extent_lba, parent.joliet_extent_len)
    } else {
        (parent.pvd_extent_lba, parent.pvd_extent_len)
    };

    let mut records = Vec::with_capacity(2 + dir.children_dirs.len() + dir.children_files.len());
    records.push(DirRecordSpec {
        extent_lba: self_lba,
        data_len: self_len,
        flags: 0x02,
        id: vec![0x00],
    });
    records.push(DirRecordSpec {
        extent_lba: par_lba,
        data_len: par_len,
        flags: 0x02,
        id: vec![0x01],
    });

    let mut named = Vec::with_capacity(dir.children_dirs.len() + dir.children_files.len());
    for &cd in &dir.children_dirs {
        let child = &dirs[cd];
        named.push(DirRecordSpec {
            extent_lba: if joliet {
                child.joliet_extent_lba
            } else {
                child.pvd_extent_lba
            },
            data_len: if joliet {
                child.joliet_extent_len
            } else {
                child.pvd_extent_len
            },
            flags: 0x02,
            id: if joliet {
                child.joliet_name.clone()
            } else {
                child.pvd_name.clone()
            },
        });
    }
    for &cf in &dir.children_files {
        let file = &files[cf];
        named.push(DirRecordSpec {
            extent_lba: file.extent_lba,
            data_len: file.size,
            flags: 0x00,
            id: if joliet {
                file.joliet_name.clone()
            } else {
                file.pvd_name.clone()
            },
        });
    }
    named.sort_by(|a, b| a.id.cmp(&b.id));
    records.extend(named);
    records
}

fn build_path_table(dirs: &[IsoDirNode], joliet: bool, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for dir in dirs {
        let id: &[u8] = if dir.id == 1 {
            &[0x00]
        } else if joliet {
            &dir.joliet_name
        } else {
            &dir.pvd_name
        };
        let lba = if joliet {
            dir.joliet_extent_lba
        } else {
            dir.pvd_extent_lba
        };
        out.push(id.len() as u8);
        out.push(0); // EA length
        if big_endian {
            out.extend_from_slice(&lba.to_be_bytes());
            out.extend_from_slice(&dir.parent_id.to_be_bytes());
        } else {
            out.extend_from_slice(&lba.to_le_bytes());
            out.extend_from_slice(&dir.parent_id.to_le_bytes());
        }
        out.extend_from_slice(id);
        if id.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn write_u16_both(dst: &mut [u8], v: u16) {
    dst[0..2].copy_from_slice(&v.to_le_bytes());
    dst[2..4].copy_from_slice(&v.to_be_bytes());
}

fn write_u32_both(dst: &mut [u8], v: u32) {
    dst[0..4].copy_from_slice(&v.to_le_bytes());
    dst[4..8].copy_from_slice(&v.to_be_bytes());
}

fn write_padded_ascii(dst: &mut [u8], text: &str) {
    dst.fill(b' ');
    let bytes = text.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

fn write_padded_utf16be(dst: &mut [u8], text: &str) {
    let mut i = 0usize;
    while i + 1 < dst.len() {
        dst[i] = 0x00;
        dst[i + 1] = b' ';
        i += 2;
    }
    let mut pos = 0usize;
    for u in text.encode_utf16() {
        if pos + 1 >= dst.len() {
            break;
        }
        let b = u.to_be_bytes();
        dst[pos] = b[0];
        dst[pos + 1] = b[1];
        pos += 2;
    }
}

fn write_root_record(dst: &mut [u8], root_lba: u32, root_len: u32) {
    dst[0] = 34;
    dst[1] = 0;
    write_u32_both(&mut dst[2..10], root_lba);
    write_u32_both(&mut dst[10..18], root_len);
    dst[18..25].copy_from_slice(&[126, 12, 30, 12, 0, 0, 0]);
    dst[25] = 0x02;
    write_u16_both(&mut dst[28..32], 1);
    dst[32] = 1;
    dst[33] = 0;
}

fn build_el_torito_catalog(
    bios: Option<(u32, u32)>,
    uefi: Option<(u32, u32)>,
) -> Result<[u8; ISO_SECTOR_SIZE], CloneError> {
    let mut cat = [0u8; ISO_SECTOR_SIZE];
    let write_validation = |buf: &mut [u8], platform: u8| {
        buf[0] = 0x01;
        buf[1] = platform;
        let id = b"SXPC FastHddClone";
        buf[4..4 + id.len()].copy_from_slice(id);
        buf[30] = 0x55;
        buf[31] = 0xAA;
        let mut sum: u16 = 0;
        for chunk in buf[0..32].as_chunks::<2>().0 {
            sum = sum.wrapping_add(u16::from_le_bytes(*chunk));
        }
        let checksum = 0u16.wrapping_sub(sum);
        buf[28..30].copy_from_slice(&checksum.to_le_bytes());
    };
    let sectors_512 = |size_bytes: u32| -> u16 { size_bytes.div_ceil(512).min(0xFFFF) as u16 };

    match (bios, uefi) {
        (Some((bios_lba, bios_size)), Some((uefi_lba, uefi_size))) => {
            write_validation(&mut cat[0..32], 0x00);
            // BIOS Default Entry
            cat[32] = 0x88;
            cat[33] = 0x00; // No Emulation
            cat[38..40].copy_from_slice(&sectors_512(bios_size).to_le_bytes());
            cat[40..44].copy_from_slice(&bios_lba.to_le_bytes());
            // UEFI Final Section Header
            cat[64] = 0x91;
            cat[65] = 0xEF;
            cat[66..68].copy_from_slice(&1u16.to_le_bytes());
            // UEFI Section Entry
            cat[96] = 0x88;
            cat[97] = 0x00; // No Emulation
            cat[102..104].copy_from_slice(&sectors_512(uefi_size).to_le_bytes());
            cat[104..108].copy_from_slice(&uefi_lba.to_le_bytes());
        }
        (None, Some((uefi_lba, uefi_size))) => {
            write_validation(&mut cat[0..32], 0xEF);
            cat[32] = 0x88;
            cat[33] = 0x00;
            cat[38..40].copy_from_slice(&sectors_512(uefi_size).to_le_bytes());
            cat[40..44].copy_from_slice(&uefi_lba.to_le_bytes());
        }
        (Some((bios_lba, bios_size)), None) => {
            write_validation(&mut cat[0..32], 0x00);
            cat[32] = 0x88;
            cat[33] = 0x00;
            cat[38..40].copy_from_slice(&sectors_512(bios_size).to_le_bytes());
            cat[40..44].copy_from_slice(&bios_lba.to_le_bytes());
        }
        (None, None) => {
            return Err(CloneError::InvalidParameter(
                "El Torito Boot Catalog 至少需要 BIOS 或 UEFI 開機映像。".to_string(),
            ));
        }
    }
    Ok(cat)
}

#[allow(clippy::too_many_arguments)]
fn build_pvd_sector(
    volume_id: &str,
    vol_space_sectors: u32,
    pt_size: u32,
    pt_l_lba: u32,
    pt_m_lba: u32,
    root_lba: u32,
    root_len: u32,
) -> [u8; ISO_SECTOR_SIZE] {
    let mut s = [0u8; ISO_SECTOR_SIZE];
    s[0] = 1; // Primary Volume Descriptor
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    write_padded_ascii(&mut s[8..40], "SXPC FASTHDDCLONE");
    write_padded_ascii(&mut s[40..72], &volume_id.to_ascii_uppercase());
    write_u32_both(&mut s[80..88], vol_space_sectors);
    write_u16_both(&mut s[120..124], 1);
    write_u16_both(&mut s[124..128], 1);
    write_u16_both(&mut s[128..132], ISO_SECTOR_SIZE as u16);
    write_u32_both(&mut s[132..140], pt_size);
    s[140..144].copy_from_slice(&pt_l_lba.to_le_bytes());
    s[148..152].copy_from_slice(&pt_m_lba.to_be_bytes());
    write_root_record(&mut s[156..190], root_lba, root_len);
    write_padded_ascii(&mut s[190..318], "SXPC FASTHDDCLONE");
    write_padded_ascii(&mut s[318..446], "SXPC FASTHDDCLONE");
    write_padded_ascii(&mut s[574..702], "SXPC(3X) FASTHDDCLONE ISO BUILDER");
    s[813..830].copy_from_slice(b"2026123012000000\0");
    s[830..847].copy_from_slice(b"2026123012000000\0");
    s[847..864].copy_from_slice(b"0000000000000000\0");
    s[864..881].copy_from_slice(b"0000000000000000\0");
    s[881] = 1;
    s
}

#[allow(clippy::too_many_arguments)]
fn build_joliet_svd_sector(
    volume_id: &str,
    vol_space_sectors: u32,
    pt_size: u32,
    pt_l_lba: u32,
    pt_m_lba: u32,
    root_lba: u32,
    root_len: u32,
) -> [u8; ISO_SECTOR_SIZE] {
    let mut s = [0u8; ISO_SECTOR_SIZE];
    s[0] = 2; // Supplementary Volume Descriptor (Joliet)
    s[1..6].copy_from_slice(b"CD001");
    s[6] = 1;
    write_padded_utf16be(&mut s[8..40], "SXPC WinPE");
    write_padded_utf16be(&mut s[40..72], volume_id);
    write_u32_both(&mut s[80..88], vol_space_sectors);
    s[88..91].copy_from_slice(&[0x25, 0x2F, 0x45]); // UCS-2 Level 3
    write_u16_both(&mut s[120..124], 1);
    write_u16_both(&mut s[124..128], 1);
    write_u16_both(&mut s[128..132], ISO_SECTOR_SIZE as u16);
    write_u32_both(&mut s[132..140], pt_size);
    s[140..144].copy_from_slice(&pt_l_lba.to_le_bytes());
    s[148..152].copy_from_slice(&pt_m_lba.to_be_bytes());
    write_root_record(&mut s[156..190], root_lba, root_len);
    write_padded_utf16be(&mut s[190..318], "SXPC 三鈊電腦");
    write_padded_utf16be(&mut s[318..446], "SXPC 三鈊電腦");
    write_padded_utf16be(&mut s[574..702], "SXPC FastHddClone (Zh-Tw)");
    s[813..830].copy_from_slice(b"2026123012000000\0");
    s[830..847].copy_from_slice(b"2026123012000000\0");
    s[847..864].copy_from_slice(b"0000000000000000\0");
    s[864..881].copy_from_slice(b"0000000000000000\0");
    s[881] = 1;
    s
}

/// 由 `staging_root` 串流產生支援 ISO 9660 + Joliet（繁體中文長檔名）+ El Torito 雙開機之 ISO 映像檔。
pub fn build_bootable_iso<F>(
    staging_root: &Path,
    output_iso: &Path,
    opts: &IsoBuildOptions,
    mut on_progress: F,
) -> Result<IsoBuildReport, CloneError>
where
    F: FnMut(f64, &str),
{
    if !staging_root.is_dir() {
        return Err(CloneError::InvalidParameter(format!(
            "ISO 來源暫存目錄不存在：{}",
            staging_root.display()
        )));
    }

    on_progress(5.0, "正在掃描 ISO 檔案結構…");

    // 1. 以 BFS 掃描所有目錄並指派 1-based 目錄 ID
    let mut dirs = vec![IsoDirNode {
        id: 1,
        parent_id: 1,
        pvd_name: vec![0x00],
        joliet_name: vec![0x00],
        children_dirs: Vec::new(),
        children_files: Vec::new(),
        pvd_extent_lba: 0,
        pvd_extent_len: 0,
        joliet_extent_lba: 0,
        joliet_extent_len: 0,
    }];
    let mut files: Vec<IsoFileNode> = Vec::new();
    let mut queue: VecDeque<(usize, PathBuf, String)> = VecDeque::new();
    queue.push_back((0, staging_root.to_path_buf(), String::new()));

    let mut total_file_bytes = 0u64;
    while let Some((dir_idx, disk_dir, rel_dir)) = queue.pop_front() {
        let mut entries = Vec::new();
        for ent in fs::read_dir(&disk_dir)
            .map_err(|e| CloneError::io(format!("讀取目錄 {}", disk_dir.display()), e))?
        {
            entries.push(
                ent.map_err(|e| CloneError::io(format!("讀取目錄項目 {}", disk_dir.display()), e))?,
            );
        }
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());

        let mut used_pvd = HashSet::new();
        let mut used_joliet = HashSet::new();
        let parent_id = dirs[dir_idx].id;

        for ent in entries {
            let path = ent.path();
            let meta = ent
                .metadata()
                .map_err(|e| CloneError::io(format!("讀取檔案屬性 {}", path.display()), e))?;
            let raw_name = ent.file_name().to_string_lossy().into_owned();
            let rel_path = if rel_dir.is_empty() {
                raw_name.clone()
            } else {
                format!("{}/{}", rel_dir, raw_name)
            };

            if meta.is_dir() {
                if dirs.len() >= u16::MAX as usize {
                    return Err(CloneError::InvalidParameter(
                        "ISO 目錄數量超出 65534 上限。".to_string(),
                    ));
                }
                let pvd_name = encode_pvd_name(&raw_name, true, &mut used_pvd);
                let joliet_name = encode_joliet_name(&raw_name, true, &mut used_joliet);
                let new_id = (dirs.len() + 1) as u16;
                let new_idx = dirs.len();
                dirs.push(IsoDirNode {
                    id: new_id,
                    parent_id,
                    pvd_name,
                    joliet_name,
                    children_dirs: Vec::new(),
                    children_files: Vec::new(),
                    pvd_extent_lba: 0,
                    pvd_extent_len: 0,
                    joliet_extent_lba: 0,
                    joliet_extent_len: 0,
                });
                dirs[dir_idx].children_dirs.push(new_idx);
                queue.push_back((new_idx, path, rel_path));
            } else if meta.is_file() {
                let len = meta.len();
                if len > u32::MAX as u64 {
                    return Err(CloneError::InvalidParameter(format!(
                        "單一檔案超過 ISO 9660 4 GiB 上限：{} ({} B)",
                        path.display(),
                        len
                    )));
                }
                let pvd_name = encode_pvd_name(&raw_name, false, &mut used_pvd);
                let joliet_name = encode_joliet_name(&raw_name, false, &mut used_joliet);
                let fidx = files.len();
                files.push(IsoFileNode {
                    disk_path: path,
                    rel_lower: normalize_rel_key(&rel_path),
                    size: len as u32,
                    pvd_name,
                    joliet_name,
                    extent_lba: 0,
                });
                dirs[dir_idx].children_files.push(fidx);
                total_file_bytes = total_file_bytes.saturating_add(len);
            }
        }
    }

    let bios_key = opts.bios_boot_rel.as_deref().map(normalize_rel_key);
    let uefi_key = opts.uefi_boot_rel.as_deref().map(normalize_rel_key);
    let bios_file_idx = bios_key
        .as_ref()
        .and_then(|k| files.iter().position(|f| &f.rel_lower == k));
    let uefi_file_idx = uefi_key
        .as_ref()
        .and_then(|k| files.iter().position(|f| &f.rel_lower == k));
    if bios_key.is_some() && bios_file_idx.is_none() {
        return Err(CloneError::InvalidParameter(format!(
            "在 ISO 來源目錄找不到 Legacy BIOS 開機檔：{}",
            opts.bios_boot_rel.as_deref().unwrap_or("")
        )));
    }
    if uefi_key.is_some() && uefi_file_idx.is_none() {
        return Err(CloneError::InvalidParameter(format!(
            "在 ISO 來源目錄找不到 UEFI 開機檔：{}",
            opts.uefi_boot_rel.as_deref().unwrap_or("")
        )));
    }

    let has_el_torito = bios_file_idx.is_some() || uefi_file_idx.is_some();

    // 2. 第一階段版面計算（描述符 + Boot Catalog + Path Tables + 目錄區 + 檔案資料區）
    let mut cur_lba = 16u32;
    let pvd_lba = cur_lba;
    cur_lba += 1;
    let el_torito_vd_lba = if has_el_torito {
        let l = cur_lba;
        cur_lba += 1;
        Some(l)
    } else {
        None
    };
    let _svd_lba = cur_lba;
    cur_lba += 1;
    let _term_lba = cur_lba;
    cur_lba += 1;

    let boot_cat_lba = if has_el_torito {
        let l = cur_lba;
        cur_lba += 1;
        Some(l)
    } else {
        None
    };

    let pvd_pt_size = build_path_table(&dirs, false, false).len() as u32;
    let pvd_pt_sectors = pvd_pt_size.div_ceil(ISO_SECTOR_SIZE as u32);
    let pvd_pt_l_lba = cur_lba;
    cur_lba += pvd_pt_sectors;
    let pvd_pt_m_lba = cur_lba;
    cur_lba += pvd_pt_sectors;

    let joliet_pt_size = build_path_table(&dirs, true, false).len() as u32;
    let joliet_pt_sectors = joliet_pt_size.div_ceil(ISO_SECTOR_SIZE as u32);
    let joliet_pt_l_lba = cur_lba;
    cur_lba += joliet_pt_sectors;
    let joliet_pt_m_lba = cur_lba;
    cur_lba += joliet_pt_sectors;

    // 預估每個目錄佔用的磁區數（僅依 record 長度，與 LBA 無關）
    for i in 0..dirs.len() {
        let recs_pvd = build_dir_records_for(&dirs, &files, i, false);
        let (sec_pvd, _) = layout_dir_extent(&recs_pvd);
        dirs[i].pvd_extent_lba = cur_lba;
        dirs[i].pvd_extent_len = sec_pvd * ISO_SECTOR_SIZE as u32;
        cur_lba += sec_pvd;
    }
    for i in 0..dirs.len() {
        let recs_j = build_dir_records_for(&dirs, &files, i, true);
        let (sec_j, _) = layout_dir_extent(&recs_j);
        dirs[i].joliet_extent_lba = cur_lba;
        dirs[i].joliet_extent_len = sec_j * ISO_SECTOR_SIZE as u32;
        cur_lba += sec_j;
    }

    // 指派每個檔案的 extent LBA（0-byte 檔案仍可安全指派當前 LBA）
    for f in &mut files {
        f.extent_lba = cur_lba;
        let sectors = f.size.div_ceil(ISO_SECTOR_SIZE as u32);
        cur_lba += sectors;
    }
    let vol_space_sectors = cur_lba + TRAILING_ZERO_SECTORS as u32;

    // 3. 建立並寫入 ISO
    if let Some(parent) = output_iso.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                CloneError::io(format!("建立 ISO 輸出目錄 {}", parent.display()), e)
            })?;
        }
    }
    let out_file = File::create(output_iso)
        .map_err(|e| CloneError::io(format!("建立 ISO 映像檔 {}", output_iso.display()), e))?;
    let mut writer = BufWriter::with_capacity(4 * 1024 * 1024, out_file);
    let zero_sector = [0u8; ISO_SECTOR_SIZE];

    // Sectors 0..16: System Area
    for _ in 0..pvd_lba {
        writer
            .write_all(&zero_sector)
            .map_err(|e| CloneError::io("寫入 ISO System Area", e))?;
    }

    // PVD
    let pvd = build_pvd_sector(
        &opts.volume_id,
        vol_space_sectors,
        pvd_pt_size,
        pvd_pt_l_lba,
        pvd_pt_m_lba,
        dirs[0].pvd_extent_lba,
        dirs[0].pvd_extent_len,
    );
    writer
        .write_all(&pvd)
        .map_err(|e| CloneError::io("寫入 ISO PVD", e))?;

    // El Torito Boot Record Volume Descriptor
    if let (Some(_), Some(cat_lba)) = (el_torito_vd_lba, boot_cat_lba) {
        let mut br = [0u8; ISO_SECTOR_SIZE];
        br[0] = 0; // Boot Record
        br[1..6].copy_from_slice(b"CD001");
        br[6] = 1;
        let spec = b"EL TORITO SPECIFICATION";
        br[7..7 + spec.len()].copy_from_slice(spec);
        br[71..75].copy_from_slice(&cat_lba.to_le_bytes());
        writer
            .write_all(&br)
            .map_err(|e| CloneError::io("寫入 El Torito Boot Record", e))?;
    }

    // Joliet SVD
    let svd = build_joliet_svd_sector(
        &opts.volume_id,
        vol_space_sectors,
        joliet_pt_size,
        joliet_pt_l_lba,
        joliet_pt_m_lba,
        dirs[0].joliet_extent_lba,
        dirs[0].joliet_extent_len,
    );
    writer
        .write_all(&svd)
        .map_err(|e| CloneError::io("寫入 Joliet SVD", e))?;

    // Volume Descriptor Set Terminator
    let mut term = [0u8; ISO_SECTOR_SIZE];
    term[0] = 255;
    term[1..6].copy_from_slice(b"CD001");
    term[6] = 1;
    writer
        .write_all(&term)
        .map_err(|e| CloneError::io("寫入 ISO Descriptor Terminator", e))?;

    // El Torito Boot Catalog
    if boot_cat_lba.is_some() {
        let bios_info = bios_file_idx.map(|i| (files[i].extent_lba, files[i].size));
        let uefi_info = uefi_file_idx.map(|i| (files[i].extent_lba, files[i].size));
        let cat = build_el_torito_catalog(bios_info, uefi_info)?;
        writer
            .write_all(&cat)
            .map_err(|e| CloneError::io("寫入 El Torito Boot Catalog", e))?;
    }

    // Path Tables
    let write_padded_table =
        |w: &mut BufWriter<File>, mut bytes: Vec<u8>| -> Result<(), CloneError> {
            let rem = bytes.len() % ISO_SECTOR_SIZE;
            if rem != 0 {
                bytes.resize(bytes.len() + (ISO_SECTOR_SIZE - rem), 0);
            }
            w.write_all(&bytes)
                .map_err(|e| CloneError::io("寫入 ISO Path Table", e))
        };
    write_padded_table(&mut writer, build_path_table(&dirs, false, false))?;
    write_padded_table(&mut writer, build_path_table(&dirs, false, true))?;
    write_padded_table(&mut writer, build_path_table(&dirs, true, false))?;
    write_padded_table(&mut writer, build_path_table(&dirs, true, true))?;

    // 目錄區
    for i in 0..dirs.len() {
        let recs = build_dir_records_for(&dirs, &files, i, false);
        let (_, bytes) = layout_dir_extent(&recs);
        writer
            .write_all(&bytes)
            .map_err(|e| CloneError::io("寫入 PVD 目錄區", e))?;
    }
    for i in 0..dirs.len() {
        let recs = build_dir_records_for(&dirs, &files, i, true);
        let (_, bytes) = layout_dir_extent(&recs);
        writer
            .write_all(&bytes)
            .map_err(|e| CloneError::io("寫入 Joliet 目錄區", e))?;
    }

    // 4. 串流寫入所有檔案資料
    let mut chunk = vec![0u8; IO_CHUNK_BYTES];
    let mut copied_bytes = 0u64;
    for f in &files {
        if f.size > 0 {
            let mut rf = File::open(&f.disk_path)
                .map_err(|e| CloneError::io(format!("讀取檔案 {}", f.disk_path.display()), e))?;
            let mut remaining = f.size as usize;
            while remaining > 0 {
                let want = remaining.min(chunk.len());
                let n = rf.read(&mut chunk[..want]).map_err(|e| {
                    CloneError::io(format!("讀取檔案 {}", f.disk_path.display()), e)
                })?;
                if n == 0 {
                    return Err(CloneError::InvalidParameter(format!(
                        "檔案長度在打包期間變動：{}",
                        f.disk_path.display()
                    )));
                }
                writer
                    .write_all(&chunk[..n])
                    .map_err(|e| CloneError::io("寫入 ISO 檔案內容", e))?;
                remaining -= n;
                copied_bytes += n as u64;
                if total_file_bytes > 0 {
                    let pct = 10.0 + (copied_bytes as f64 / total_file_bytes as f64) * 85.0;
                    on_progress(pct, &format!("正在封裝 ISO：{}", f.rel_lower));
                }
            }
            let pad = (f.size as usize) % ISO_SECTOR_SIZE;
            if pad != 0 {
                writer
                    .write_all(&zero_sector[..ISO_SECTOR_SIZE - pad])
                    .map_err(|e| CloneError::io("寫入 ISO 磁區對齊補零", e))?;
            }
        }
    }

    for _ in 0..TRAILING_ZERO_SECTORS {
        writer
            .write_all(&zero_sector)
            .map_err(|e| CloneError::io("寫入 ISO 結尾磁區", e))?;
    }
    writer
        .flush()
        .map_err(|e| CloneError::io("刷新 ISO 緩衝區", e))?;
    let total_bytes = vol_space_sectors as u64 * ISO_SECTOR_SIZE as u64;
    on_progress(100.0, "可開機 ISO 映像檔建立完成！");

    Ok(IsoBuildReport {
        output_path: output_iso.to_path_buf(),
        total_bytes,
        total_sectors: vol_space_sectors,
        file_count: files.len(),
        has_bios_boot: bios_file_idx.is_some(),
        has_uefi_boot: uefi_file_idx.is_some(),
    })
}
